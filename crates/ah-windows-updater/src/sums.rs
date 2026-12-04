// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `windows/latest/SHA256SUMS`, parsed and searched exactly as
//! `install/install.ps1` does (`ConvertFrom-AhSha256Sums`,
//! `Select-AhRelease`), with the same error texts, so the script and the
//! updater always name the same release and the same bytes
//! (specs/Packaging.md, "Windows Updates", **Source**). The texts are
//! compared with the script's by `windows_update_verdict_parity` on the
//! fixtures in `tests/fixtures/sha256sums/`.

use crate::version::is_version_format;

/// The lines of a SHA256SUMS file, in file order: (file name, hash).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sums {
    entries: Vec<(String, String)>,
}

impl Sums {
    /// The (file name, lower-case hex SHA-256) pairs, in file order.
    pub fn entries(&self) -> &[(String, String)] {
        &self.entries
    }
}

fn is_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(b) if b.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

/// `ConvertFrom-AhSha256Sums`: GNU sha256sum's format, `<64 lower-case
/// hex><space><space or *><file name>`, one line per file, LF or CRLF;
/// empty lines skipped. Refuses anything else, a name that is a path, a name
/// listed twice (compared case-insensitively, as the script's `[ordered]`
/// dictionary does) and a file that lists nothing. Errors start with
/// `SHA256SUMS: `.
/// <https://www.gnu.org/software/coreutils/manual/html_node/md5sum-invocation.html>
pub fn parse_sums(text: &str) -> Result<Sums, String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    for (index, raw) in text.split('\n').enumerate() {
        let n = index + 1;
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let malformed = || format!("SHA256SUMS: line {n} is malformed");
        // All 66 leading characters are ASCII when the line is well formed,
        // so byte offsets are character offsets.
        let bytes = line.as_bytes();
        if bytes.len() < 67
            || !bytes[..64].iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
            || bytes[64] != b' '
            || !matches!(bytes[65], b' ' | b'*')
        {
            return Err(malformed());
        }
        let hash = &line[..64];
        let name = &line[66..];
        if !is_name(name) {
            return Err(malformed());
        }
        if name.contains("..") {
            return Err(format!("SHA256SUMS: line {n} names a path"));
        }
        if entries.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
            return Err(format!("SHA256SUMS: {name} is listed twice"));
        }
        entries.push((name.to_string(), hash.to_string()));
    }
    if entries.is_empty() {
        return Err("SHA256SUMS: the file lists no file".to_string());
    }
    Ok(Sums { entries })
}

/// The supported MSI architectures, as they appear in file names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    X64,
    Arm64,
}

impl Arch {
    /// The name in `AgentHarbor-<ver>-<arch>.msi`.
    pub fn as_str(self) -> &'static str {
        match self {
            Arch::X64 => "x64",
            Arch::Arm64 => "arm64",
        }
    }

    /// Parses `x64` or `arm64` (the helper's `--arch`).
    pub fn parse(s: &str) -> Option<Arch> {
        match s {
            "x64" => Some(Arch::X64),
            "arm64" => Some(Arch::Arm64),
            _ => None,
        }
    }
}

/// `Resolve-AhArchitecture`: `PROCESSOR_ARCHITECTURE` to the MSI's
/// architecture (`AMD64` → x64, `ARM64` → arm64, case-insensitive), or
/// `None`. The script matches `^(?i:amd64)$`, and .NET's `$` also matches
/// before one final newline, so that is accepted too.
pub fn resolve_architecture(native: &str) -> Option<Arch> {
    let n = native.strip_suffix('\n').unwrap_or(native);
    if n.eq_ignore_ascii_case("amd64") {
        Some(Arch::X64)
    } else if n.eq_ignore_ascii_case("arm64") {
        Some(Arch::Arm64)
    } else {
        None
    }
}

/// One release line: `AgentHarbor-<version>-<arch>.msi`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub file_name: String,
    pub hash: String,
}

/// Why no release could be selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectError {
    /// No line for the architecture. For the updater this is not an error
    /// but "no update" (arm64 is not published yet;
    /// bpp-windows-updater-question.md §3.2).
    NoArchitecture(String),
    /// Any other refusal: the file cannot be used.
    Invalid(String),
}

impl SelectError {
    /// The script's error text.
    pub fn message(&self) -> &str {
        match self {
            SelectError::NoArchitecture(m) | SelectError::Invalid(m) => m,
        }
    }
}

/// `Select-AhRelease` with `-RequestedVersion latest`: the one line
/// `AgentHarbor-<ver>-<arch>.msi` (case-sensitive; `<ver>` is everything
/// between the first `AgentHarbor-` and the last `-<arch>.msi`), whose
/// version must pass `Test-AhVersionFormat`, not be `latest` and not start
/// with `v`.
pub fn select_release(sums: &Sums, arch: Arch) -> Result<Release, SelectError> {
    let a = arch.as_str();
    let suffix = format!("-{a}.msi");
    let hits: Vec<Release> = sums
        .entries
        .iter()
        .filter_map(|(name, hash)| {
            let version = name.strip_prefix("AgentHarbor-")?.strip_suffix(&suffix)?;
            (!version.is_empty()).then(|| Release {
                version: version.to_string(),
                file_name: name.clone(),
                hash: hash.clone(),
            })
        })
        .collect();
    match hits.len() {
        0 => Err(SelectError::NoArchitecture(format!(
            "SHA256SUMS: no {a} MSI is listed"
        ))),
        1 => {
            let r = hits.into_iter().next().expect("one hit");
            // The script compares with `-eq 'latest'`, which ignores case.
            if r.version.eq_ignore_ascii_case("latest")
                || !is_version_format(&r.version)
                || r.version.starts_with('v')
            {
                return Err(SelectError::Invalid(format!(
                    "SHA256SUMS: {} carries no valid version",
                    r.file_name
                )));
            }
            Ok(r)
        }
        _ => Err(SelectError::Invalid(format!(
            "SHA256SUMS: more than one {a} MSI is listed"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H1: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const H2: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    fn line(hash: &str, sep: &str, name: &str) -> String {
        format!("{hash} {sep}{name}")
    }

    #[test]
    fn parses_lf_crlf_binary_marker_and_blank_lines() {
        let text = format!(
            "{}\r\n\n{}\n",
            line(H1, " ", "AgentHarbor-0.7.1-x64.msi"),
            line(H2, "*", "AgentHarbor-0.7.1-arm64.msi")
        );
        let s = parse_sums(&text).unwrap();
        assert_eq!(
            s.entries(),
            [
                ("AgentHarbor-0.7.1-x64.msi".to_string(), H1.to_string()),
                ("AgentHarbor-0.7.1-arm64.msi".to_string(), H2.to_string())
            ]
        );
    }

    #[test]
    fn malformed_lines_are_numbered_from_one_counting_blank_lines() {
        let upper = H1.to_uppercase();
        let short = &H1[..63];
        for (text, n) in [
            (format!("\n{}", line(&upper, " ", "a.msi")), 2),
            (line(short, " ", "a.msi"), 1),
            (format!("{H1}  "), 1),
            (format!("{H1} -a.msi"), 1),
            (format!("{H1}\ta.msi"), 1),
            (format!("{H1}   a.msi"), 1),
            (line(H1, " ", "-a.msi"), 1),
            (line(H1, " ", ".a.msi"), 1),
            (line(H1, " ", "a b.msi"), 1),
            (line(H1, " ", "a/b.msi"), 1),
            (line(H1, " ", "a\\b.msi"), 1),
            (line(H1, " ", "a.msi "), 1),
            (line(H1, " ", "ä.msi"), 1),
            (format!("{}\n{}\n", line(H1, " ", "a.msi"), "garbage"), 2),
            (
                format!(
                    "{}\r\r\n{}\rx\n",
                    line(H1, " ", "a.msi"),
                    line(H2, " ", "b")
                ),
                2,
            ),
        ] {
            assert_eq!(
                parse_sums(&text),
                Err(format!("SHA256SUMS: line {n} is malformed")),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_name_with_dot_dot_names_a_path() {
        assert_eq!(
            parse_sums(&format!(
                "{}\n{}",
                line(H1, " ", "a.msi"),
                line(H2, " ", "a..msi")
            )),
            Err("SHA256SUMS: line 2 names a path".to_string())
        );
    }

    #[test]
    fn a_name_listed_twice_is_refused_ignoring_case() {
        assert_eq!(
            parse_sums(&format!(
                "{}\n{}",
                line(H1, " ", "a.msi"),
                line(H2, "*", "a.msi")
            )),
            Err("SHA256SUMS: a.msi is listed twice".to_string())
        );
        assert_eq!(
            parse_sums(&format!(
                "{}\n{}",
                line(H1, " ", "a.msi"),
                line(H2, " ", "A.MSI")
            )),
            Err("SHA256SUMS: A.MSI is listed twice".to_string())
        );
    }

    #[test]
    fn an_empty_file_lists_no_file() {
        for text in ["", "\n", "\r\n\r\n", "\n\n\n"] {
            assert_eq!(
                parse_sums(text),
                Err("SHA256SUMS: the file lists no file".to_string())
            );
        }
    }

    fn sums(names: &[&str]) -> Sums {
        let text: Vec<String> = names.iter().map(|n| line(H1, " ", n)).collect();
        parse_sums(&text.join("\n")).unwrap()
    }

    #[test]
    fn selects_the_one_line_of_the_architecture() {
        let s = sums(&[
            "AgentHarbor-0.7.1-x64.msi",
            "AgentHarbor-0.7.1-arm64.msi",
            "ah-0.7.1-x64.zip",
        ]);
        assert_eq!(
            select_release(&s, Arch::X64).unwrap(),
            Release {
                version: "0.7.1".into(),
                file_name: "AgentHarbor-0.7.1-x64.msi".into(),
                hash: H1.into()
            }
        );
        assert_eq!(select_release(&s, Arch::Arm64).unwrap().version, "0.7.1");
        let pre = sums(&["AgentHarbor-0.8.0-rc.1-x64.msi"]);
        assert_eq!(
            select_release(&pre, Arch::X64).unwrap().version,
            "0.8.0-rc.1"
        );
    }

    #[test]
    fn no_line_for_the_architecture_is_its_own_case() {
        let s = sums(&["AgentHarbor-0.7.1-x64.msi"]);
        assert_eq!(
            select_release(&s, Arch::Arm64),
            Err(SelectError::NoArchitecture(
                "SHA256SUMS: no arm64 MSI is listed".into()
            ))
        );
        // Case-sensitive, as the script's -cmatch.
        let s = sums(&["agentharbor-0.7.1-x64.msi", "AgentHarbor-0.7.2-X64.msi"]);
        assert_eq!(
            select_release(&s, Arch::X64).unwrap_err().message(),
            "SHA256SUMS: no x64 MSI is listed"
        );
    }

    #[test]
    fn two_lines_for_the_architecture_are_refused() {
        let s = sums(&["AgentHarbor-0.7.1-x64.msi", "AgentHarbor-0.7.2-x64.msi"]);
        assert_eq!(
            select_release(&s, Arch::X64),
            Err(SelectError::Invalid(
                "SHA256SUMS: more than one x64 MSI is listed".into()
            ))
        );
    }

    #[test]
    fn an_invalid_version_is_refused() {
        for name in [
            "AgentHarbor-latest-x64.msi",
            "AgentHarbor-LATEST-x64.msi",
            "AgentHarbor-v0.7.1-x64.msi",
            "AgentHarbor-0.7-x64.msi",
            "AgentHarbor-x-x64.msi",
        ] {
            assert_eq!(
                select_release(&sums(&[name]), Arch::X64),
                Err(SelectError::Invalid(format!(
                    "SHA256SUMS: {name} carries no valid version"
                ))),
                "{name}"
            );
        }
    }

    #[test]
    fn the_version_is_everything_before_the_last_architecture_suffix() {
        // `^AgentHarbor-(.+)-x64\.msi\z` is greedy, and `0.7.1-arm64` is a
        // valid pre-release version for Test-AhVersionFormat: the script
        // accepts this name, so the helper does too.
        let s = sums(&["AgentHarbor-0.7.1-arm64-x64.msi"]);
        assert_eq!(
            select_release(&s, Arch::X64).unwrap().version,
            "0.7.1-arm64"
        );
    }

    #[test]
    fn native_architecture_resolution() {
        assert_eq!(resolve_architecture("AMD64"), Some(Arch::X64));
        assert_eq!(resolve_architecture("amd64"), Some(Arch::X64));
        assert_eq!(resolve_architecture("ARM64"), Some(Arch::Arm64));
        assert_eq!(resolve_architecture("AMD64\n"), Some(Arch::X64));
        for other in ["x86", "IA64", "", "AMD64\n\n", " AMD64", "AMD64\r\n"] {
            assert_eq!(resolve_architecture(other), None, "{other:?}");
        }
    }
}
