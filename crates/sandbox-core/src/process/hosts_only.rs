// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hosts-only name resolution for offline sandboxes.
//!
//! This is the name-resolution boundary the bubblewrap provider
//! (`SandboxPolicy::network_egress_allowlist`, retired in Bwrap-Retirement
//! M4) gave an offline delegated-agent session, rebuilt on sandbox-core's own
//! mount namespace:
//!
//! - `/etc/hosts` is replaced by a synthesized file mapping `localhost` and
//!   every allowlisted name to the loopback address;
//! - `/etc/resolv.conf` is replaced by an empty file (no name server);
//! - the `hosts:` line of `/etc/nsswitch.conf` becomes `hosts: files`, so the
//!   C library never consults DNS (or `mdns`, `myhostname`, `resolve`, ...);
//!   the other databases (`passwd`, `group`, ...) are kept as the host has
//!   them, so user lookups keep working;
//! - a host `nscd` socket is hidden, because glibc would otherwise send the
//!   lookup to the host's caching daemon, which resolves outside the sandbox.
//!
//! The result: `getaddrinfo()` succeeds only for allowlisted names. Like the
//! bubblewrap boundary it replaces, this is a *resolver* boundary, not a
//! *connect* boundary, which is why [`super::ProcessManager`] only accepts it
//! together with a private network namespace without internet access (where
//! nothing but loopback is reachable anyway).
//!
//! File formats: `hosts(5)` <https://man7.org/linux/man-pages/man5/hosts.5.html>,
//! `resolv.conf(5)` <https://man7.org/linux/man-pages/man5/resolv.conf.5.html>,
//! `nsswitch.conf(5)` <https://man7.org/linux/man-pages/man5/nsswitch.conf.5.html>.

use std::path::{Path, PathBuf};

use nix::mount::{MsFlags, mount};
use sandbox_fs::mount_api;
use tracing::debug;

use super::ProcessManager;
use crate::Result;
use crate::error::Error;

/// Maximum length of a DNS name in its textual form (RFC 1035 §2.3.4).
const MAX_NAME_LEN: usize = 253;
/// Maximum length of a single label (RFC 1035 §2.3.4).
const MAX_LABEL_LEN: usize = 63;

/// Why a name was rejected for hosts-only resolution.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostnameError {
    /// The name is empty.
    #[error("empty host name")]
    Empty,
    /// The name is a wildcard pattern, which `/etc/hosts` cannot express.
    #[error("{0:?}: wildcards are not supported by hosts-only resolution; list exact names")]
    Wildcard(String),
    /// The name is longer than DNS allows.
    #[error("{0:?}: longer than {MAX_NAME_LEN} characters")]
    TooLong(String),
    /// A label is empty, too long, or contains a character outside
    /// `[A-Za-z0-9-]`, or starts or ends with `-` (RFC 1123 §2.1).
    #[error("{0:?}: not a valid host name (labels must be 1-63 letters, digits or inner hyphens)")]
    Invalid(String),
}

/// Validate one name for an `/etc/hosts` entry.
///
/// The check is deliberately strict (RFC 1123 host names): every name ends
/// up as a token in a whitespace-separated file the C library parses, so
/// anything with whitespace, `#` (a comment), or other punctuation could
/// smuggle in extra entries. Wildcards are rejected with a dedicated error
/// because they are a natural thing to try and `/etc/hosts` cannot express
/// them.
pub fn validate_hostname(name: &str) -> std::result::Result<(), HostnameError> {
    if name.is_empty() {
        return Err(HostnameError::Empty);
    }
    if name.contains('*') {
        return Err(HostnameError::Wildcard(name.to_string()));
    }
    if name.len() > MAX_NAME_LEN {
        return Err(HostnameError::TooLong(name.to_string()));
    }
    let label_ok = |label: &str| {
        !label.is_empty()
            && label.len() <= MAX_LABEL_LEN
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if name.split('.').all(label_ok) {
        Ok(())
    } else {
        Err(HostnameError::Invalid(name.to_string()))
    }
}

/// Render the synthesized `/etc/hosts`: `localhost` on both loopback
/// addresses, then every allowlisted name on `127.0.0.1` (the mapping the
/// bubblewrap provider used), deduplicated case-insensitively in the order
/// given. Fails on the first invalid name.
pub fn render_hosts_file(names: &[String]) -> std::result::Result<String, HostnameError> {
    let mut hosts = String::from("127.0.0.1 localhost\n::1 localhost\n");
    let mut seen: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        validate_hostname(name)?;
        let folded = name.to_ascii_lowercase();
        if folded == "localhost" || seen.contains(&folded) {
            continue;
        }
        hosts.push_str("127.0.0.1 ");
        hosts.push_str(name);
        hosts.push('\n');
        seen.push(folded);
    }
    Ok(hosts)
}

/// Return `existing` (the host's `nsswitch.conf`, if readable) with its
/// `hosts:` line replaced by `hosts: <sources>`, keeping every other line
/// verbatim. A missing `hosts:` line is appended; an unreadable host file
/// yields a minimal `files`-only configuration plus the `hosts:` line.
pub(crate) fn nsswitch_with_hosts_sources(existing: Option<&str>, sources: &str) -> String {
    let hosts_line = format!("hosts: {sources}\n");
    let Some(existing) = existing else {
        return format!("passwd: files\ngroup: files\nshadow: files\n{hosts_line}");
    };
    let mut out = String::with_capacity(existing.len() + hosts_line.len());
    let mut replaced = false;
    for line in existing.lines() {
        if line.trim_start().starts_with("hosts:") {
            if !replaced {
                out.push_str(&hosts_line);
            }
            // A second `hosts:` line would override the first; drop it.
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !replaced {
        out.push_str(&hosts_line);
    }
    out
}

/// One file the guest sees replaced.
struct Replacement {
    /// Name of the staged file inside the staging directory.
    staged_name: &'static str,
    /// The guest path to replace.
    target: &'static str,
    /// Contents of the replacement.
    contents: String,
    /// Whether a missing target aborts the launch. A host without
    /// `/etc/resolv.conf` already has no name server configured, so that one
    /// is optional; without `/etc/hosts` or `/etc/nsswitch.conf` there is
    /// nothing to mount over (and no way to create it under a host-owned
    /// `/etc`), so the boundary could not be established.
    required: bool,
}

impl ProcessManager {
    /// Replace the guest's resolver configuration (see the module docs).
    ///
    /// Runs in the sandbox child after the private `/tmp` exists and before
    /// the tree is sealed. Every step fails closed.
    pub(super) fn install_hosts_only_resolution(&self, hosts_file: &str) -> Result<()> {
        let fail = |what: String| Error::Execution(format!("hosts-only name resolution: {what}"));

        // Stage the files in a tmpfs of their own under the private /tmp and
        // detach it once the files are bound into place: the bind mounts keep
        // the files alive, while the guest has no path left at which to edit
        // them (it could otherwise rewrite its own /etc/hosts through /tmp).
        let staging = PathBuf::from(format!("/tmp/.ah-hosts-only-{}", std::process::id()));
        std::fs::create_dir_all(&staging)
            .map_err(|e| fail(format!("create staging dir {}: {e}", staging.display())))?;
        mount_api::mount_tmpfs(&staging, "size=64k,mode=0755")
            .map_err(|e| fail(format!("mount staging tmpfs: {e}")))?;

        let nsswitch = nsswitch_with_hosts_sources(
            std::fs::read_to_string("/etc/nsswitch.conf").ok().as_deref(),
            "files",
        );
        let replacements = [
            Replacement {
                staged_name: "hosts",
                target: "/etc/hosts",
                contents: hosts_file.to_string(),
                required: true,
            },
            Replacement {
                staged_name: "resolv.conf",
                target: "/etc/resolv.conf",
                contents: String::new(),
                required: false,
            },
            Replacement {
                staged_name: "nsswitch.conf",
                target: "/etc/nsswitch.conf",
                contents: nsswitch,
                required: true,
            },
        ];

        for replacement in &replacements {
            let staged = staging.join(replacement.staged_name);
            std::fs::write(&staged, &replacement.contents)
                .map_err(|e| fail(format!("stage {}: {e}", staged.display())))?;
            // On NixOS the targets are symlinks into /etc/static and the Nix
            // store; mount the replacement over the file they resolve to, so
            // the read-only flag below applies to exactly that mount.
            let target = match std::fs::canonicalize(replacement.target) {
                Ok(target) => target,
                Err(e) if !replacement.required => {
                    debug!(
                        target = replacement.target,
                        error = %e,
                        "optional resolver file absent on the host; nothing to replace"
                    );
                    continue;
                }
                Err(e) => {
                    return Err(fail(format!(
                        "{} cannot be replaced: {e}",
                        replacement.target
                    )));
                }
            };
            bind_read_only(&staged, &target).map_err(|e| {
                fail(format!(
                    "replace {} ({}): {e}",
                    replacement.target,
                    target.display()
                ))
            })?;
            debug!(
                target = replacement.target,
                resolved = %target.display(),
                "resolver file replaced for hosts-only resolution"
            );
        }

        mount_api::detach(&staging).map_err(|e| fail(format!("detach staging tmpfs: {e}")))?;

        // glibc asks a running nscd before reading nsswitch.conf; the host's
        // nscd would resolve any name on the host's network.
        self.hide_nscd_socket()?;
        Ok(())
    }
}

/// Bind `source` over `target` and make that mount read-only.
fn bind_read_only(source: &Path, target: &Path) -> std::result::Result<(), String> {
    mount(
        Some(source),
        target,
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .map_err(|e| format!("bind mount: {e}"))?;
    mount_api::set_readonly_recursive(target, true).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// Ordinary host names (including digits, hyphens and a single label)
    /// are accepted.
    #[test]
    fn valid_hostnames_are_accepted() {
        for ok in [
            "mastodon.social",
            "localhost",
            "a-b.example.co.uk",
            "x1",
            "1.2.3.4",
        ] {
            assert_eq!(validate_hostname(ok), Ok(()), "{ok}");
        }
        let longest_label = "a".repeat(MAX_LABEL_LEN);
        assert_eq!(validate_hostname(&longest_label), Ok(()));
    }

    /// Anything that could add a token to the hosts file, or that is not a
    /// host name, is rejected; wildcards get their own explanation.
    #[test]
    fn invalid_hostnames_are_rejected() {
        assert_eq!(validate_hostname(""), Err(HostnameError::Empty));
        assert!(matches!(
            validate_hostname("*.example.com"),
            Err(HostnameError::Wildcard(_))
        ));
        for bad in [
            "bad host",
            "evil.com\n127.0.0.1 bank.com",
            "a#comment",
            "-lead.example",
            "trail-.example",
            "double..dot",
            "trailing.",
            ".leading",
            "under_score",
            "tab\tname",
        ] {
            assert!(
                matches!(validate_hostname(bad), Err(HostnameError::Invalid(_))),
                "{bad:?} must be rejected"
            );
        }
        assert!(matches!(
            validate_hostname(&"a".repeat(MAX_LABEL_LEN + 1)),
            Err(HostnameError::Invalid(_))
        ));
        let too_long = vec!["a".repeat(60); 5].join(".");
        assert!(matches!(
            validate_hostname(&too_long),
            Err(HostnameError::TooLong(_))
        ));
    }

    /// The rendered file maps localhost on both families and each listed
    /// name once, in order, on 127.0.0.1.
    #[test]
    fn hosts_file_lists_localhost_and_each_name_once() {
        let rendered = render_hosts_file(&names(&[
            "mastodon.social",
            "Example.org",
            "example.ORG",
            "localhost",
        ]))
        .expect("valid names");
        assert_eq!(
            rendered,
            "127.0.0.1 localhost\n::1 localhost\n127.0.0.1 mastodon.social\n127.0.0.1 Example.org\n"
        );
        assert_eq!(
            render_hosts_file(&[]).expect("empty allowlist"),
            "127.0.0.1 localhost\n::1 localhost\n"
        );
    }

    /// One bad entry rejects the whole allowlist (no partial file).
    #[test]
    fn hosts_file_rejects_the_allowlist_on_a_bad_name() {
        assert!(render_hosts_file(&names(&["ok.example", "bad host"])).is_err());
    }

    /// Only the `hosts:` line changes; duplicates of it are dropped and a
    /// missing one is appended.
    #[test]
    fn nsswitch_rewrite_replaces_only_the_hosts_line() {
        let host = "# comment\npasswd: files systemd\nhosts: mymachines mdns_minimal [NOTFOUND=return] resolve files myhostname dns\ngroup: files\nhosts: dns\n";
        assert_eq!(
            nsswitch_with_hosts_sources(Some(host), "files"),
            "# comment\npasswd: files systemd\nhosts: files\ngroup: files\n"
        );
        assert_eq!(
            nsswitch_with_hosts_sources(Some("passwd: files\n"), "files dns"),
            "passwd: files\nhosts: files dns\n"
        );
        assert_eq!(
            nsswitch_with_hosts_sources(None, "files"),
            "passwd: files\ngroup: files\nshadow: files\nhosts: files\n"
        );
    }

    /// The length limit is inclusive: a name of exactly 253 characters is a
    /// host name ("longer than 253 characters" is the refusal), one more is
    /// too long.
    #[test]
    fn a_name_of_exactly_the_maximum_length_is_accepted() {
        let label = "a".repeat(MAX_LABEL_LEN);
        // Three 63-character labels, one of 61, and three dots.
        let longest = format!("{label}.{label}.{label}.{}", "b".repeat(61));
        assert_eq!(longest.len(), MAX_NAME_LEN);
        assert_eq!(validate_hostname(&longest), Ok(()));
        assert!(matches!(
            validate_hostname(&format!("{longest}c")),
            Err(HostnameError::TooLong(_))
        ));
    }
}
