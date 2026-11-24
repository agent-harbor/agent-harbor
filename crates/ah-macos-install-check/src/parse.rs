// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Readers for the output of the macOS tools the check runs. Each is a plain
//! function over text, so it is tested on every platform; the texts in the
//! tests are the shapes these tools print.
//!
//! - `codesign -dvvv <path|pid>` prints `Key=Value` lines on stderr
//!   (`TeamIdentifier=…`, `CDHash=…`); an ad-hoc signature has
//!   `TeamIdentifier=not set`. See `man codesign`.
//! - `launchctl print <domain>/<label>` prints the service as a brace block
//!   whose own properties are indented by one tab (`state = running`,
//!   `pid = 123`, `program = /path`, `arguments = { … }`); nested blocks are
//!   indented further. See `man launchctl`.
//! - `launchctl print-disabled <domain>` lists `"<label>" => disabled` (or
//!   `=> true` on older releases) for each service the user switched off.
//! - `security cms -D -i <profile>` prints a provisioning profile's payload,
//!   an XML property list with top-level `Name` and `ExpirationDate`
//!   (https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles).

use chrono::{DateTime, Utc};

/// A `Key=Value` field of `codesign -dvvv` output.
pub fn codesign_field(output: &str, key: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        (k.trim() == key).then(|| v.trim().to_string())
    })
}

/// The signing team of `codesign -dvvv` output; `None` for an ad-hoc or
/// unsigned file.
pub fn codesign_team(output: &str) -> Option<String> {
    codesign_field(output, "TeamIdentifier").filter(|t| !t.is_empty() && t != "not set")
}

/// What `launchctl print` says about one service.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchdService {
    /// `state` (`running`, `not running`, `waiting`, …).
    pub state: Option<String>,
    pub pid: Option<u32>,
    /// `program`, or else the first of `arguments`.
    pub program: Option<String>,
}

impl LaunchdService {
    pub fn is_running(&self) -> bool {
        self.state.as_deref() == Some("running") && self.pid.is_some()
    }
}

/// Read the service's own properties from `launchctl print` output.
pub fn parse_launchctl_print(output: &str) -> LaunchdService {
    let mut service = LaunchdService::default();
    let mut first_argument: Option<String> = None;
    let mut in_arguments = false;
    for line in output.lines() {
        if in_arguments {
            if line.trim() == "}" {
                in_arguments = false;
            } else if first_argument.is_none() && line.starts_with("\t\t") {
                first_argument = Some(line.trim().to_string());
            }
            continue;
        }
        // The service's own properties: exactly one leading tab.
        let Some(rest) = line.strip_prefix('\t') else {
            continue;
        };
        if rest.starts_with('\t') {
            continue;
        }
        let Some((key, value)) = rest.split_once(" = ") else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "state" if service.state.is_none() => service.state = Some(value.to_string()),
            "pid" if service.pid.is_none() => service.pid = value.parse().ok(),
            "program" if service.program.is_none() => service.program = Some(value.to_string()),
            "arguments" if value == "{" => in_arguments = true,
            _ => {}
        }
    }
    if service.program.is_none() {
        service.program = first_argument;
    }
    service
}

/// Whether `launchctl print-disabled` lists `label` as disabled.
pub fn launchd_label_disabled(output: &str, label: &str) -> bool {
    let quoted = format!("\"{label}\"");
    output.lines().any(|line| {
        let line = line.trim();
        line.starts_with(&quoted)
            && line
                .split_once("=>")
                .map(|(_, v)| matches!(v.trim(), "disabled" | "true"))
                .unwrap_or(false)
    })
}

/// The fields of a provisioning profile the check reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileFields {
    pub name: Option<String>,
    pub expiration: DateTime<Utc>,
}

/// Read `Name` and `ExpirationDate` from the top-level dictionary of a
/// decoded profile (an XML property list). Keys of nested dictionaries (the
/// entitlements) are not read.
pub fn parse_profile_plist(xml: &str) -> Result<ProfileFields, String> {
    let mut depth = 0usize;
    let mut pending_key: Option<String> = None;
    let mut name = None;
    let mut expiration = None;
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        let close = rest.find('>').ok_or("unterminated tag")?;
        let tag = &rest[1..close];
        rest = &rest[close + 1..];
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        match tag {
            "dict" => depth += 1,
            "/dict" => depth = depth.saturating_sub(1),
            "dict/" => {}
            "key" | "string" | "date" => {
                let end_tag = format!("</{tag}>");
                let end = rest.find(&end_tag).ok_or_else(|| format!("unterminated <{tag}>"))?;
                let text = xml_unescape(&rest[..end]);
                rest = &rest[end + end_tag.len()..];
                if depth != 1 {
                    continue;
                }
                if tag == "key" {
                    pending_key = Some(text);
                    continue;
                }
                match (pending_key.take().as_deref(), tag) {
                    (Some("Name"), "string") => name = Some(text),
                    (Some("ExpirationDate"), "date") => {
                        expiration = Some(
                            DateTime::parse_from_rfc3339(text.trim())
                                .map_err(|e| format!("ExpirationDate {text:?}: {e}"))?
                                .with_timezone(&Utc),
                        );
                    }
                    _ => {}
                }
            }
            _ => {
                // Any other value ends the pending key's entry.
                if depth == 1 && !tag.starts_with('/') {
                    pending_key = None;
                }
            }
        }
    }
    Ok(ProfileFields {
        name,
        expiration: expiration.ok_or("the profile has no ExpirationDate")?,
    })
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODESIGN: &str = "Executable=/Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor\n\
Identifier=com.agentharbor.AgentHarbor\nFormat=app bundle with Mach-O thin (arm64)\n\
CDHash=0a1b2c3d4e5f\nAuthority=Developer ID Application: Example Inc (ABCDE12345)\n\
TeamIdentifier=ABCDE12345\nSealed Resources version=2 rules=13 files=200\n";

    #[test]
    fn codesign_fields_and_team() {
        assert_eq!(
            codesign_field(CODESIGN, "CDHash").as_deref(),
            Some("0a1b2c3d4e5f")
        );
        assert_eq!(codesign_team(CODESIGN).as_deref(), Some("ABCDE12345"));
        assert_eq!(
            codesign_team("Signature=adhoc\nTeamIdentifier=not set\n"),
            None
        );
        assert_eq!(codesign_team("code object is not signed at all\n"), None);
    }

    pub(crate) const LAUNCHCTL_RUNNING: &str = "system/com.agentharbor.daemon = {\n\
\tactive count = 1\n\
\tpath = /Library/LaunchDaemons/com.agentharbor.daemon.plist\n\
\ttype = LaunchDaemon\n\
\tstate = running\n\
\n\
\tprogram = /Library/Application Support/Agent Harbor/privileged/current/bin/ah-fs-snapshots-daemon\n\
\targuments = {\n\
\t\t/Library/Application Support/Agent Harbor/privileged/current/bin/ah-fs-snapshots-daemon\n\
\t\tstart\n\
\t}\n\
\n\
\tpid = 4242\n\
\tendpoints = {\n\
\t\tstate = active\n\
\t}\n\
}\n";

    #[test]
    fn launchctl_print_reads_the_services_own_properties() {
        let s = parse_launchctl_print(LAUNCHCTL_RUNNING);
        assert_eq!(s.state.as_deref(), Some("running"));
        assert_eq!(s.pid, Some(4242));
        assert_eq!(
            s.program.as_deref(),
            Some(
                "/Library/Application Support/Agent Harbor/privileged/current/bin/ah-fs-snapshots-daemon"
            )
        );
        assert!(s.is_running());
    }

    #[test]
    fn launchctl_print_falls_back_to_the_first_argument_and_reads_not_running() {
        let text = "gui/501/com.agent-harbor.background = {\n\tstate = not running\n\targuments = {\n\t\t/Applications/X.app/Contents/MacOS/ah-background\n\t\trun\n\t}\n}\n";
        let s = parse_launchctl_print(text);
        assert_eq!(s.state.as_deref(), Some("not running"));
        assert_eq!(s.pid, None);
        assert_eq!(
            s.program.as_deref(),
            Some("/Applications/X.app/Contents/MacOS/ah-background")
        );
        assert!(!s.is_running());
    }

    #[test]
    fn print_disabled_reads_both_spellings() {
        let text = "disabled services = {\n\t\"com.apple.x\" => enabled\n\t\"com.agent-harbor.background\" => disabled\n}\n";
        assert!(launchd_label_disabled(text, "com.agent-harbor.background"));
        assert!(!launchd_label_disabled(text, "com.apple.x"));
        assert!(launchd_label_disabled("\t\"a.b\" => true\n", "a.b"));
        assert!(!launchd_label_disabled("\t\"a.b\" => false\n", "a.b"));
        assert!(!launchd_label_disabled("", "a.b"));
    }

    pub(crate) fn profile_xml(name: &str, expiration: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>AppIDName</key>
	<string>Agent Harbor</string>
	<key>CreationDate</key>
	<date>2026-01-01T00:00:00Z</date>
	<key>Entitlements</key>
	<dict>
		<key>Name</key>
		<string>nested, not the profile name</string>
		<key>com.apple.developer.fskit.fsmodule</key>
		<true/>
	</dict>
	<key>ExpirationDate</key>
	<date>{expiration}</date>
	<key>IsXcodeManaged</key>
	<false/>
	<key>Name</key>
	<string>{name}</string>
	<key>TeamIdentifier</key>
	<array>
		<string>ABCDE12345</string>
	</array>
</dict>
</plist>
"#
        )
    }

    #[test]
    fn profile_name_and_expiry_come_from_the_top_level_dict() {
        let f =
            parse_profile_plist(&profile_xml("AH &amp; FSKit", "2027-01-15T12:00:00Z")).unwrap();
        assert_eq!(f.name.as_deref(), Some("AH & FSKit"));
        assert_eq!(f.expiration.to_rfc3339(), "2027-01-15T12:00:00+00:00");
    }

    #[test]
    fn a_profile_without_an_expiry_is_an_error() {
        let err =
            parse_profile_plist("<plist><dict><key>Name</key><string>x</string></dict></plist>")
                .unwrap_err();
        assert!(err.contains("ExpirationDate"), "{err}");
    }
}
