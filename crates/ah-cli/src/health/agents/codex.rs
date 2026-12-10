// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex health check implementation

use crate::health::types::AgentHealthStatus;
use tracing::debug;

/// Get Codex health status
pub async fn check_codex_health() -> Option<AgentHealthStatus> {
    debug!("Starting Codex CLI health check");
    let codex_agent = ah_agents::codex();

    // Use structured status function
    let codex_status = codex_agent.get_codex_status().await;

    let mut status = AgentHealthStatus::new("Codex CLI")
        .with_availability(codex_status.available, codex_status.version)
        .with_auth(
            codex_status.authenticated,
            codex_status.auth_method,
            codex_status.auth_source,
        );

    if let Some(error) = codex_status.error {
        debug!(error = %error, "Codex CLI health check encountered error");
        status = status.with_error(error);
    }

    // ripgrep is a soft dependency of the packaged Codex in every format
    // (specs/Packaging.md § System Dependencies, "agent-harbor-ai-tools"):
    // nothing fails without it, but the user is told how to install it.
    if codex_status.available {
        let os_release = std::fs::read_to_string("/etc/os-release").ok();
        if let Some(note) = ripgrep_note(which::which("rg").is_ok(), os_release.as_deref()) {
            status = status.with_note(note);
        }
    }

    if !codex_status.authenticated && codex_status.available {
        debug!("Codex CLI is available but not authenticated");
        status = status.with_note(
            "Try setting OPENAI_API_KEY environment variable or logging in with Codex auth",
        );
    } else if codex_status.authenticated {
        debug!("Codex CLI is authenticated");
    }

    Some(status)
}

/// The note for a host whose `PATH` has no `rg`, naming the fix for its
/// distribution, or `None` when `rg` is there. `os_release` is the content of
/// `/etc/os-release`, `None` where there is none (macOS).
fn ripgrep_note(rg_on_path: bool, os_release: Option<&str>) -> Option<String> {
    if rg_on_path {
        return None;
    }
    Some(format!(
        "ripgrep (rg) is not installed. Nothing fails without it: Codex searches with grep \
         and find instead, which is slower on a large tree. To install it: {}",
        ripgrep_fix_hint(os_release)
    ))
}

/// How to install ripgrep on this host: the distribution family is found
/// through `ID`, then each word of `ID_LIKE`, as the install script does
/// (install/lib/common.sh, `linux_family_of_word` and `ripgrep_fix_hint`).
/// RHEL 9 and its rebuilds ship ripgrep only in EPEL.
fn ripgrep_fix_hint(os_release: Option<&str>) -> &'static str {
    // os-release(5): KEY=value lines, values optionally quoted
    // (https://www.freedesktop.org/software/systemd/man/latest/os-release.html).
    let field = |key: &str| -> String {
        os_release
            .unwrap_or_default()
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(|value| value.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
            .unwrap_or_default()
    };
    let (id, id_like) = (field("ID"), field("ID_LIKE"));
    for word in std::iter::once(id.as_str()).chain(id_like.split_whitespace()) {
        let hint = match word {
            "debian" | "ubuntu" | "linuxmint" | "pop" | "elementary" | "zorin" | "raspbian"
            | "kali" => "sudo apt-get install ripgrep",
            "fedora" => "sudo dnf install ripgrep",
            "rhel" | "centos" | "rocky" | "almalinux" | "ol" | "amzn" | "scientific" => {
                "enable EPEL (https://docs.fedoraproject.org/en-US/epel/getting-started/), then: sudo dnf install ripgrep"
            }
            "arch" | "manjaro" | "endeavouros" => "sudo pacman -S ripgrep",
            "alpine" => "sudo apk add ripgrep",
            _ => continue,
        };
        return hint;
    }
    "install ripgrep"
}

#[cfg(test)]
mod ripgrep_note_tests {
    use super::ripgrep_note;

    const RG_MISSING: &str = "ripgrep (rg) is not installed";

    fn note_for(os_release: &str) -> String {
        ripgrep_note(false, Some(os_release)).expect("a host without rg gets a note")
    }

    #[test]
    fn no_note_when_rg_is_on_path() {
        assert_eq!(
            ripgrep_note(true, Some("ID=rocky\nID_LIKE=\"rhel centos fedora\"\n")),
            None
        );
        assert_eq!(ripgrep_note(true, None), None);
    }

    /// The fix named for each family matches the install script's
    /// (install/lib/common.sh, ripgrep_fix_hint), found through ID, then each
    /// word of ID_LIKE (os-release(5): values may be quoted).
    #[test]
    fn the_note_names_the_fix_for_the_hosts_distribution() {
        for (os_release, fix) in [
            (
                "ID=ubuntu\nID_LIKE=debian\n",
                "sudo apt-get install ripgrep",
            ),
            (
                "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n",
                "sudo apt-get install ripgrep",
            ),
            ("ID=fedora\n", "sudo dnf install ripgrep"),
            (
                "ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n",
                "enable EPEL (https://docs.fedoraproject.org/en-US/epel/getting-started/), then: sudo dnf install ripgrep",
            ),
            (
                "ID=almalinux\n",
                "enable EPEL (https://docs.fedoraproject.org/en-US/epel/getting-started/), then: sudo dnf install ripgrep",
            ),
            ("ID=arch\n", "sudo pacman -S ripgrep"),
            ("ID=endeavouros\nID_LIKE=arch\n", "sudo pacman -S ripgrep"),
            ("ID=alpine\n", "sudo apk add ripgrep"),
            ("ID=gentoo\n", "install ripgrep"),
        ] {
            let note = note_for(os_release);
            assert!(note.contains(RG_MISSING), "{os_release:?}: {note}");
            assert!(note.ends_with(fix), "{os_release:?}: {note}");
        }
    }

    #[test]
    fn a_host_without_os_release_gets_the_generic_fix() {
        let note = ripgrep_note(false, None).expect("note");
        assert!(note.ends_with("install ripgrep"), "{note}");
    }
}
