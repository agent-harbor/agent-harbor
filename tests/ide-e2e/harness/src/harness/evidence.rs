// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Editor-side data captured when a scenario fails.
#[derive(Debug, Clone)]
pub struct EvidenceInput {
    pub failure_summary: String,
    pub editor_log: String,
    pub request_ids: Vec<String>,
    pub screen_snapshot: String,
    pub dom_snapshot: Option<String>,
    pub workspace_roots: Vec<PathBuf>,
}

impl EvidenceInput {
    pub fn new(failure_summary: impl Into<String>) -> Self {
        Self {
            failure_summary: failure_summary.into(),
            editor_log: String::new(),
            request_ids: Vec::new(),
            screen_snapshot: String::new(),
            dom_snapshot: None,
            workspace_roots: Vec::new(),
        }
    }
}

/// Compact console-facing pointer to a full evidence bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceBundleSummary {
    pub evidence_dir: PathBuf,
    pub console_summary: String,
}

#[derive(Debug, Serialize)]
struct WorkspaceHashReport {
    roots: BTreeMap<String, BTreeMap<String, String>>,
}

pub(crate) fn write_failure_evidence(
    evidence_dir: &Path,
    scenario_path: &Path,
    daemon_log_path: &Path,
    llm_request_log_path: &Path,
    input: EvidenceInput,
) -> Result<EvidenceBundleSummary> {
    fs::create_dir_all(evidence_dir)
        .with_context(|| format!("creating evidence dir {}", evidence_dir.display()))?;

    copy_required_artifact(
        daemon_log_path,
        &evidence_dir.join("daemon.log"),
        "daemon log",
    )?;
    copy_optional_artifact(
        llm_request_log_path,
        &evidence_dir.join("llm-mock-requests.jsonl"),
    )?;

    fs::copy(scenario_path, evidence_dir.join("scenario.yaml")).with_context(|| {
        format!(
            "copying scenario YAML from {} into evidence bundle",
            scenario_path.display()
        )
    })?;
    fs::write(evidence_dir.join("editor.log"), input.editor_log)
        .context("writing editor evidence log")?;
    fs::write(evidence_dir.join("screen.txt"), input.screen_snapshot)
        .context("writing screen snapshot")?;
    if let Some(dom) = input.dom_snapshot {
        fs::write(evidence_dir.join("dom.html"), dom).context("writing DOM snapshot")?;
    }
    fs::write(
        evidence_dir.join("request-ids.json"),
        serde_json::to_vec_pretty(&input.request_ids)?,
    )
    .context("writing request id evidence")?;

    let workspace_report = WorkspaceHashReport {
        roots: workspace_hashes(&input.workspace_roots)?,
    };
    fs::write(
        evidence_dir.join("workspace-hashes.json"),
        serde_json::to_vec_pretty(&workspace_report)?,
    )
    .context("writing workspace hash evidence")?;

    let console_summary = format!(
        "editor scenario failed: {}; evidence: {}",
        compact_one_line(&input.failure_summary),
        evidence_dir.display()
    );

    Ok(EvidenceBundleSummary {
        evidence_dir: evidence_dir.to_path_buf(),
        console_summary,
    })
}

fn copy_required_artifact(source: &Path, dest: &Path, artifact_name: &str) -> Result<()> {
    if source == dest {
        ensure_non_empty_file(source, artifact_name)?;
        return Ok(());
    }

    ensure_non_empty_file(source, artifact_name)?;
    fs::copy(source, dest).with_context(|| {
        format!(
            "copying evidence artifact {} to {}",
            source.display(),
            dest.display()
        )
    })?;
    ensure_non_empty_file(dest, artifact_name)
}

fn copy_optional_artifact(source: &Path, dest: &Path) -> Result<()> {
    if source == dest {
        return Ok(());
    }

    match fs::metadata(source) {
        Ok(metadata) if metadata.is_file() => {
            fs::copy(source, dest).map(|_| ()).with_context(|| {
                format!(
                    "copying optional evidence artifact {} to {}",
                    source.display(),
                    dest.display()
                )
            })
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("reading optional evidence artifact {}", source.display())),
    }
}

fn ensure_non_empty_file(path: &Path, artifact_name: &str) -> Result<()> {
    let metadata = fs::metadata(path).with_context(|| {
        format!(
            "required evidence artifact `{artifact_name}` missing at {}",
            path.display()
        )
    })?;
    if !metadata.is_file() {
        anyhow::bail!(
            "required evidence artifact `{artifact_name}` is not a file: {}",
            path.display()
        );
    }
    if metadata.len() == 0 {
        anyhow::bail!(
            "required evidence artifact `{artifact_name}` is empty: {}",
            path.display()
        );
    }
    Ok(())
}

fn compact_one_line(text: &str) -> String {
    let mut compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    const MAX_SUMMARY_CHARS: usize = 180;
    if compact.len() > MAX_SUMMARY_CHARS {
        compact.truncate(MAX_SUMMARY_CHARS);
        compact.push_str("...");
    }
    compact
}

fn workspace_hashes(roots: &[PathBuf]) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let mut report = BTreeMap::new();
    for root in roots {
        let mut files = BTreeMap::new();
        if root.exists() {
            collect_hashes(root, root, &mut files)?;
        }
        report.insert(root.display().to_string(), files);
    }
    Ok(report)
}

fn collect_hashes(root: &Path, current: &Path, files: &mut BTreeMap<String, String>) -> Result<()> {
    for entry in fs::read_dir(current)
        .with_context(|| format!("reading workspace dir {}", current.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            collect_hashes(root, &path, files)?;
        } else if metadata.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            files.insert(rel, hash_file(&path)?);
        }
    }
    Ok(())
}

fn hash_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("opening workspace file {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("reading workspace file {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}
