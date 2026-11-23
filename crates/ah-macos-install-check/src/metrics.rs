// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provisioning-profile expiry as a node-exporter textfile metric
//! (specs/Packaging.md PKG-AREQ8 item 12; the alert over it is BPP-M4 (g) in
//! `metacraft-labs/infra`).
//!
//! The file is `agent_harbor_provisioning_profiles.prom` in the textfile
//! directory, in the Prometheus text exposition format
//! (https://prometheus.io/docs/instrumenting/exposition_formats/), written to
//! a temporary file and renamed, so node-exporter never reads half a file
//! (https://github.com/prometheus/node_exporter#textfile-collector):
//!
//! ```text
//! # HELP agent_harbor_provisioning_profile_expiry_timestamp_seconds …
//! # TYPE agent_harbor_provisioning_profile_expiry_timestamp_seconds gauge
//! agent_harbor_provisioning_profile_expiry_timestamp_seconds{app="…",profile="…",path="…"} 1798761600
//! ```
//!
//! Each run rewrites the whole file, so a profile the installed app no
//! longer embeds stops being reported.

use crate::report::ProfileInfo;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The metric's name.
pub const PROFILE_EXPIRY_METRIC: &str =
    "agent_harbor_provisioning_profile_expiry_timestamp_seconds";
/// The textfile's name.
pub const PROFILE_METRIC_FILE: &str = "agent_harbor_provisioning_profiles.prom";

/// What [`write_profile_metrics`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetricWrite {
    Written(PathBuf),
    /// The textfile directory does not exist: this Mac runs no node-exporter.
    NoTextfileDir,
}

/// The textfile's content.
pub fn render_profile_metrics(app: &Path, profiles: &[ProfileInfo]) -> String {
    let mut out = format!(
        "# HELP {PROFILE_EXPIRY_METRIC} When a provisioning profile embedded in the installed Agent Harbor app expires (Unix time).\n\
         # TYPE {PROFILE_EXPIRY_METRIC} gauge\n"
    );
    for p in profiles {
        out.push_str(&format!(
            "{PROFILE_EXPIRY_METRIC}{{app=\"{}\",profile=\"{}\",path=\"{}\"}} {}\n",
            label_value(&app.display().to_string()),
            label_value(&p.name),
            label_value(&p.path.display().to_string()),
            p.expires_at.timestamp()
        ));
    }
    out
}

/// Escape a label value: backslash, double quote and line feed.
fn label_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

/// Write the metric into `dir`, when it exists.
pub fn write_profile_metrics(
    dir: &Path,
    app: &Path,
    profiles: &[ProfileInfo],
) -> io::Result<MetricWrite> {
    if !dir.is_dir() {
        return Ok(MetricWrite::NoTextfileDir);
    }
    let path = dir.join(PROFILE_METRIC_FILE);
    let tmp = dir.join(format!(".{PROFILE_METRIC_FILE}.{}", std::process::id()));
    let written = fs::write(&tmp, render_profile_metrics(app, profiles))
        .and_then(|()| fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.map(|()| MetricWrite::Written(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn profile(name: &str) -> ProfileInfo {
        ProfileInfo {
            name: name.into(),
            path: "Contents/embedded.provisionprofile".into(),
            expires_at: DateTime::parse_from_rfc3339("2027-01-01T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
            days_left: 39,
        }
    }

    #[test]
    fn the_textfile_has_one_series_per_profile_with_escaped_labels() {
        let text = render_profile_metrics(
            Path::new("/Applications/Agent Harbor.app"),
            &[profile("AH \"FSKit\"")],
        );
        assert!(text.contains(&format!("# TYPE {PROFILE_EXPIRY_METRIC} gauge\n")));
        assert!(text.ends_with(&format!(
            "{PROFILE_EXPIRY_METRIC}{{app=\"/Applications/Agent Harbor.app\",profile=\"AH \\\"FSKit\\\"\",path=\"Contents/embedded.provisionprofile\"}} 1798761600\n"
        )));
    }

    #[test]
    fn it_is_written_only_into_an_existing_directory_and_replaced_whole() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("textfile");
        assert_eq!(
            write_profile_metrics(&missing, Path::new("/A.app"), &[profile("p")]).unwrap(),
            MetricWrite::NoTextfileDir
        );
        assert!(!missing.exists());

        fs::create_dir(&missing).unwrap();
        let path = missing.join(PROFILE_METRIC_FILE);
        assert_eq!(
            write_profile_metrics(&missing, Path::new("/A.app"), &[profile("p")]).unwrap(),
            MetricWrite::Written(path.clone())
        );
        assert!(fs::read_to_string(&path).unwrap().contains("profile=\"p\""));
        write_profile_metrics(&missing, Path::new("/A.app"), &[]).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("profile="));
        assert_eq!(
            fs::read_dir(&missing).unwrap().count(),
            1,
            "no temporary file is left"
        );
    }
}
