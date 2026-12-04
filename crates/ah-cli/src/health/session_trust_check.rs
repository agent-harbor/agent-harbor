// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `session-trust` check of the registry (`specs/CLI/repo.md` § "Check
//! registry and issues", "Session trust files").
//!
//! A launch gives the agent trust variables that name a CA file in the
//! launch's directory, such as `NODE_EXTRA_CA_CERTS`. A process reads that
//! file when it starts, so a file that has gone means every process the agent
//! starts from then on cannot verify the proxy's certificates. Node reports
//! that as `SELF_SIGNED_CERT_IN_CHAIN`. Launches before the launch directory
//! was held lost the file to the `/tmp` cleaner ten days in (issue
//! `2026-11-30-the-tmp-cleaner-deletes-a-live-sessions-proxy-ca-file-ten-days-after-its-launch`).
//!
//! The check reads the environment each of the user's running processes was
//! started with, whichever `ah` launched it, and reports each trust file named
//! there that does not exist. It is read-only. Linux reads
//! `/proc/<pid>/environ`. Other platforms are not covered yet.

#[cfg(target_os = "linux")]
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};

use async_trait::async_trait;

use super::checks::{CheckReport, CheckStatus, HealthCheck, HealthContext};
#[cfg(target_os = "linux")]
use super::checks::{Finding, Severity};

/// The check's id.
const ID: &str = "session-trust";

/// The trust variables a launch sets, each naming a file a process reads
/// when it starts (`llm_api_proxy::trust_env`).
#[cfg(target_os = "linux")]
const TRUST_VARIABLES: [&str; 5] = [
    llm_api_proxy::trust_env::NODE_EXTRA_CA_CERTS,
    llm_api_proxy::trust_env::SSL_CERT_FILE,
    llm_api_proxy::trust_env::CURL_CA_BUNDLE,
    llm_api_proxy::trust_env::CODEX_CA_CERTIFICATE,
    llm_api_proxy::trust_env::GOOSE_CA_CERT_PATH,
];

/// The most process ids one finding lists; the rest are counted.
#[cfg(target_os = "linux")]
const LISTED_PIDS: usize = 8;

/// The session-trust check (`--checks session-trust`).
pub struct SessionTrustCheck;

/// A trust file that running processes name and that does not exist.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MissingTrustFile {
    /// The file, as the variable names it.
    pub path: PathBuf,
    /// The variables that name it, sorted.
    pub variables: Vec<&'static str>,
    /// The processes that were started with it, ascending.
    pub pids: Vec<u32>,
}

#[async_trait]
impl HealthCheck for SessionTrustCheck {
    fn id(&self) -> &'static str {
        ID
    }

    async fn run(&self, _ctx: &HealthContext) -> CheckReport {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: `geteuid` has no preconditions and cannot fail.
            let uid = unsafe { libc::geteuid() };
            match tokio::task::spawn_blocking(move || missing_trust_files(Path::new("/proc"), uid))
                .await
            {
                Ok(Ok(missing)) => report(&missing),
                Ok(Err(error)) => unknown(format!("cannot list the processes: {error}")),
                Err(error) => unknown(format!("the process scan did not finish: {error}")),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            CheckReport {
                id: ID,
                status: CheckStatus::NotApplicable,
                section: None,
                findings: Vec::new(),
            }
        }
    }
}

/// The report for a scan's result: one warning per missing file.
#[cfg(target_os = "linux")]
pub(crate) fn report(missing: &[MissingTrustFile]) -> CheckReport {
    let findings: Vec<Finding> = missing.iter().map(finding).collect();
    CheckReport {
        id: ID,
        status: if findings.is_empty() {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        section: None,
        findings,
    }
}

/// A check that could not read the processes.
#[cfg(target_os = "linux")]
fn unknown(error: String) -> CheckReport {
    CheckReport {
        id: ID,
        status: CheckStatus::Unknown,
        section: Some(serde_json::json!({ "error": error })),
        findings: Vec::new(),
    }
}

#[cfg(target_os = "linux")]
fn finding(missing: &MissingTrustFile) -> Finding {
    let count = missing.pids.len();
    let mut pids: Vec<String> = missing.pids.iter().take(LISTED_PIDS).map(u32::to_string).collect();
    if count > LISTED_PIDS {
        pids.push(format!("and {} more", count - LISTED_PIDS));
    }
    Finding {
        id: format!("{ID}.missing-ca-file"),
        severity: Severity::Warning,
        summary: format!(
            "{count} running process{} trust {}, which no longer exists.",
            if count == 1 { "" } else { "es" },
            missing.path.display()
        ),
        detail: Some(format!(
            "Named by {} in the environment of process{} {}. A process they start \
             from now on cannot verify the proxy's certificates (Node reports \
             SELF_SIGNED_CERT_IN_CHAIN). A launch's CA file under $TMPDIR is deleted \
             by the /tmp cleaner ten days after the launch unless the launch holds \
             its directory; restart the session to give it a new one.",
            missing.variables.join(", "),
            if count == 1 { "" } else { "es" },
            pids.join(", ")
        )),
        fix: None,
    }
}

/// Every trust file that a process of `uid` under `proc_root` names and that
/// does not exist, by file. A process that ends during the scan, or whose
/// environment cannot be read, is passed over. A variable whose value is
/// empty or relative is not a file a launch wrote, and is passed over too.
///
/// # Errors
/// `proc_root` cannot be listed.
#[cfg(target_os = "linux")]
pub(crate) fn missing_trust_files(
    proc_root: &Path,
    uid: u32,
) -> std::io::Result<Vec<MissingTrustFile>> {
    use std::os::unix::fs::MetadataExt as _;
    let mut by_path: BTreeMap<PathBuf, MissingTrustFile> = BTreeMap::new();
    for entry in std::fs::read_dir(proc_root)? {
        let Ok(entry) = entry else { continue };
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        if !entry.metadata().is_ok_and(|meta| meta.uid() == uid) {
            continue;
        }
        let Ok(environ) = std::fs::read(entry.path().join("environ")) else {
            continue;
        };
        for (variable, value) in trust_variables(&environ) {
            let path = PathBuf::from(value);
            if !path.is_absolute() || path.exists() {
                continue;
            }
            let missing = by_path.entry(path.clone()).or_insert_with(|| MissingTrustFile {
                path,
                variables: Vec::new(),
                pids: Vec::new(),
            });
            if !missing.variables.contains(&variable) {
                missing.variables.push(variable);
                missing.variables.sort_unstable();
            }
            missing.pids.push(pid);
        }
    }
    let mut missing: Vec<MissingTrustFile> = by_path.into_values().collect();
    for file in &mut missing {
        file.pids.sort_unstable();
        file.pids.dedup();
    }
    Ok(missing)
}

/// The trust variables set to a non-empty value in a NUL-separated
/// environment block (`/proc/<pid>/environ`).
#[cfg(target_os = "linux")]
fn trust_variables(environ: &[u8]) -> Vec<(&'static str, std::ffi::OsString)> {
    use std::os::unix::ffi::OsStrExt as _;
    environ
        .split(|byte| *byte == 0)
        .filter_map(|assignment| {
            let equals = assignment.iter().position(|byte| *byte == b'=')?;
            let (name, value) = (&assignment[..equals], &assignment[equals + 1..]);
            let variable = TRUST_VARIABLES.iter().find(|known| known.as_bytes() == name)?;
            (!value.is_empty())
                .then(|| (*variable, std::ffi::OsStr::from_bytes(value).to_os_string()))
        })
        .collect()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Parsing: only the trust variables, only non-empty values, and a value
    /// may hold `=`.
    #[test]
    fn only_non_empty_trust_variables_are_read() {
        let block = b"HOME=/h\0NODE_EXTRA_CA_CERTS=/x/ca=1.pem\0SSL_CERT_FILE=\0NODE_EXTRA_CA_CERTS_X=/y\0CURL_CA_BUNDLE=/z\0";
        let found = trust_variables(block);
        assert_eq!(
            found,
            vec![
                ("NODE_EXTRA_CA_CERTS", "/x/ca=1.pem".into()),
                ("CURL_CA_BUNDLE", "/z".into()),
            ]
        );
    }

    /// The real boundary: two child processes started with the trust
    /// variables a launch sets. One names a CA file that exists; the other
    /// names one that was deleted after it started, as the `/tmp` cleaner
    /// did. The scan of the real `/proc` reports the second file with that
    /// process and its variables, and does not report the first.
    #[test]
    fn a_running_process_whose_ca_file_is_gone_is_reported() {
        let temp = tempfile::tempdir().expect("dir");
        let kept = temp.path().join("kept").join("remote-proxy-ca.pem");
        let gone = temp.path().join("gone").join("remote-proxy-ca.pem");
        for file in [&kept, &gone] {
            std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            std::fs::write(file, "CA").expect("write");
        }
        let spawn = |ca: &Path| {
            ChildGuard(
                std::process::Command::new("sleep")
                    .arg("60")
                    .env("NODE_EXTRA_CA_CERTS", ca)
                    .env("CURL_CA_BUNDLE", ca)
                    .spawn()
                    .expect("spawn sleep"),
            )
        };
        let healthy = spawn(&kept);
        let stale = spawn(&gone);
        std::fs::remove_file(&gone).expect("remove");

        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        let missing = missing_trust_files(Path::new("/proc"), uid).expect("scan");
        let reported = missing
            .iter()
            .find(|file| file.path == gone)
            .unwrap_or_else(|| panic!("the deleted CA file is reported: {missing:?}"));
        assert!(reported.pids.contains(&stale.0.id()), "{reported:?}");
        assert!(!reported.pids.contains(&healthy.0.id()), "{reported:?}");
        assert_eq!(
            reported.variables,
            vec!["CURL_CA_BUNDLE", "NODE_EXTRA_CA_CERTS"]
        );
        assert!(
            missing.iter().all(|file| file.path != kept),
            "control: an existing CA file is not reported: {missing:?}"
        );

        let report = report(std::slice::from_ref(reported));
        assert_eq!(report.status, CheckStatus::Warning);
        let finding = &report.findings[0];
        assert_eq!(finding.id, "session-trust.missing-ca-file");
        assert!(
            finding.summary.contains(&gone.display().to_string()),
            "{finding:?}"
        );
        let detail = finding.detail.as_deref().expect("detail");
        assert!(detail.contains(&stale.0.id().to_string()), "{detail}");
        assert!(
            detail.contains("CURL_CA_BUNDLE, NODE_EXTRA_CA_CERTS"),
            "{detail}"
        );
    }

    /// Nothing missing is an `ok` report with no findings.
    #[test]
    fn nothing_missing_is_ok() {
        let report = report(&[]);
        assert_eq!(report.status, CheckStatus::Ok);
        assert!(report.findings.is_empty());
    }

    /// Kills and reaps the child when the test ends, pass or fail.
    struct ChildGuard(std::process::Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
