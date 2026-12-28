// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared host-file source resolution for cache identity and materialization.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// A host-file source could not be resolved to a usable file.
#[derive(Debug, Error)]
pub(crate) enum HostFileSourceError {
    #[error("host_file source '{input}' has malformed interpolation at byte {offset}: {reason}")]
    MalformedInterpolation {
        input: String,
        offset: usize,
        reason: String,
    },

    #[error(
        "host_file source '{input}' requires environment variable '{variable}', but it is unset"
    )]
    UnsetVariable { input: String, variable: String },

    #[error("host_file source '{input}' resolved to missing file '{}'", path.display())]
    Missing { input: String, path: PathBuf },

    #[error("host_file source '{input}' resolved to '{}', which is not a regular file", path.display())]
    NotRegularFile { input: String, path: PathBuf },

    #[error("host_file source '{input}' resolved to unreadable file '{}': {error}", path.display())]
    Unreadable {
        input: String,
        path: PathBuf,
        #[source]
        error: std::io::Error,
    },
}

impl HostFileSourceError {
    fn permits_optional_absence(&self) -> bool {
        matches!(self, Self::UnsetVariable { .. } | Self::Missing { .. })
    }
}

/// Resolve and verify one `[[stage.host_file]].source`.
///
/// `Ok(None)` is reserved for an optional source whose environment variable is
/// unset or whose resolved path does not exist. Malformed interpolation,
/// directories, and unreadable files fail even when the entry is optional.
pub(crate) fn resolve_host_file_source(
    source: &str,
    recipe_root: &Path,
    optional: bool,
) -> Result<Option<PathBuf>, HostFileSourceError> {
    match resolve_host_file_source_with(source, recipe_root, |name| std::env::var_os(name)) {
        Ok(path) => Ok(Some(path)),
        Err(error) if optional && error.permits_optional_absence() => Ok(None),
        Err(error) => Err(error),
    }
}

fn resolve_host_file_source_with<F>(
    source: &str,
    recipe_root: &Path,
    mut environment: F,
) -> Result<PathBuf, HostFileSourceError>
where
    F: FnMut(&str) -> Option<OsString>,
{
    let expanded = expand_path(source, &mut environment)?;
    let expanded_path = PathBuf::from(expanded);
    let path = if expanded_path.is_relative() {
        recipe_root.join(expanded_path)
    } else {
        expanded_path
    };

    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(HostFileSourceError::Missing {
                input: source.to_string(),
                path,
            });
        }
        Err(error) => {
            return Err(HostFileSourceError::Unreadable {
                input: source.to_string(),
                path,
                error,
            });
        }
    };
    if !metadata.is_file() {
        return Err(HostFileSourceError::NotRegularFile {
            input: source.to_string(),
            path,
        });
    }
    // Non-blocking, so a FIFO swapped in after the check above cannot stall
    // the build here; the copy refuses anything but a regular file.
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NONBLOCK);
    open.open(&path).map_err(|error| HostFileSourceError::Unreadable {
        input: source.to_string(),
        path: path.clone(),
        error,
    })?;
    Ok(path)
}

pub(crate) fn expand_path<F>(
    source: &str,
    environment: &mut F,
) -> Result<OsString, HostFileSourceError>
where
    F: FnMut(&str) -> Option<OsString>,
{
    let mut expanded = OsString::new();
    let mut cursor = 0;
    while let Some(start_relative) = source[cursor..].find("${") {
        let start = cursor + start_relative;
        expanded.push(&source[cursor..start]);
        let expression_start = start + 2;
        let Some(end_relative) = source[expression_start..].find('}') else {
            return Err(malformed(
                source,
                start,
                "missing closing '}' for '${' expression",
            ));
        };
        let end = expression_start + end_relative;
        let expression = &source[expression_start..end];
        if expression.contains("${") {
            return Err(malformed(
                source,
                start,
                "nested interpolation is not supported",
            ));
        }

        let (variable, fallback) = match expression.split_once(":-") {
            Some((variable, fallback)) => {
                if fallback.is_empty() {
                    return Err(malformed(source, start, "fallback must not be empty"));
                }
                if fallback.contains(['$', '{', '}']) {
                    return Err(malformed(
                        source,
                        start,
                        "fallback must be a literal path fragment without shell expansion",
                    ));
                }
                (variable, Some(fallback))
            }
            None => (expression, None),
        };
        if !valid_environment_name(variable) {
            return Err(malformed(
                source,
                start,
                "expected VAR or VAR:-literal-fallback with a valid environment variable name",
            ));
        }

        match (environment(variable), fallback) {
            (Some(value), _) if !value.is_empty() => expanded.push(value),
            (Some(_), Some(fallback)) | (None, Some(fallback)) => expanded.push(fallback),
            (Some(_), None) => {
                // `${VAR}` preserves an explicitly empty value. Only the `:-`
                // operator treats empty as a reason to select its fallback.
            }
            (None, None) => {
                return Err(HostFileSourceError::UnsetVariable {
                    input: source.to_string(),
                    variable: variable.to_string(),
                });
            }
        }
        cursor = end + 1;
    }
    expanded.push(&source[cursor..]);

    let path = Path::new(&expanded);
    if path == Path::new("~") || path.starts_with("~/") {
        let home = environment("HOME").ok_or_else(|| HostFileSourceError::UnsetVariable {
            input: source.to_string(),
            variable: "HOME".to_string(),
        })?;
        let mut home_path = PathBuf::from(home);
        if let Ok(relative) = path.strip_prefix("~") {
            if !relative.as_os_str().is_empty() {
                home_path.push(relative);
            }
        }
        return Ok(home_path.into_os_string());
    }
    if source.starts_with('~') {
        return Err(malformed(
            source,
            0,
            "only '~' and '~/' home-directory expansion are supported",
        ));
    }
    Ok(expanded)
}

fn valid_environment_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn malformed(source: &str, offset: usize, reason: &str) -> HostFileSourceError {
    HostFileSourceError::MalformedInterpolation {
        input: source.to_string(),
        offset,
        reason: reason.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::{HostFileSourceError, expand_path};

    fn expand(
        source: &str,
        environment: &[(&str, OsString)],
    ) -> Result<OsString, HostFileSourceError> {
        let environment = environment
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.clone()))
            .collect::<BTreeMap<_, _>>();
        expand_path(source, &mut |name| environment.get(name).cloned())
    }

    #[test]
    fn interpolation_selects_values_fallbacks_and_literal_suffixes() {
        let populated = [("TARGET", OsString::from("external-target"))];
        assert_eq!(
            expand("${TARGET:-target}/debug/ah", &populated).unwrap(),
            OsString::from("external-target/debug/ah")
        );
        assert_eq!(
            expand("prefix-${TARGET}-suffix", &populated).unwrap(),
            OsString::from("prefix-external-target-suffix")
        );
        assert_eq!(
            expand("${TARGET}/${TARGET}/ah", &populated).unwrap(),
            OsString::from("external-target/external-target/ah")
        );

        let empty = [("TARGET", OsString::new())];
        assert_eq!(
            expand("${TARGET:-target}/debug/ah", &empty).unwrap(),
            OsString::from("target/debug/ah")
        );
        assert_eq!(
            expand("${TARGET}/debug/ah", &empty).unwrap(),
            OsString::from("/debug/ah")
        );
        assert_eq!(
            expand("${TARGET:-target}/debug/ah", &[]).unwrap(),
            OsString::from("target/debug/ah")
        );
    }

    #[test]
    fn interpolation_preserves_unicode_and_non_utf8_environment_values() {
        assert_eq!(
            expand(
                "${TARGET}/carrier-é",
                &[("TARGET", OsString::from("répertoire"))],
            )
            .unwrap(),
            OsString::from("répertoire/carrier-é")
        );

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;

            let value = OsString::from_vec(b"target-\xff".to_vec());
            let mut expected = value.clone();
            expected.push("/debug/ah");
            assert_eq!(
                expand("${TARGET}/debug/ah", &[("TARGET", value)]).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn interpolation_and_tilde_syntax_fail_closed() {
        for source in [
            "${}",
            "${TARGET",
            "${TARGET-default}",
            "${TARGET:-}",
            "${TARGET:-$HOME}",
            "${TARGET:-${HOME}}",
        ] {
            assert!(
                matches!(
                    expand(source, &[]),
                    Err(HostFileSourceError::MalformedInterpolation { .. })
                ),
                "{source:?} must be rejected as malformed"
            );
        }

        let home = [("HOME", OsString::from("/home/tester"))];
        assert_eq!(expand("~", &home).unwrap(), OsString::from("/home/tester"));
        // `expand_path` resolves a HOST path, so it joins with the host separator
        // and the result is `\`-joined on Windows. Pin the semantics -- HOME joined
        // with the remainder after `~` -- rather than one platform's spelling, which
        // is what the previous hard-coded `/home/tester/carrier` literal asserted.
        assert_eq!(
            expand("~/carrier", &home).unwrap(),
            PathBuf::from("/home/tester").join("carrier").into_os_string()
        );
        assert!(matches!(
            expand("~another-user/carrier", &home),
            Err(HostFileSourceError::MalformedInterpolation { .. })
        ));
        assert!(matches!(
            expand("~/carrier", &[]),
            Err(HostFileSourceError::UnsetVariable { variable, .. }) if variable == "HOME"
        ));
    }
}
