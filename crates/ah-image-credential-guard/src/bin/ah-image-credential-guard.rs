// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-image-credential-guard` CLI.
//!
//! Invoked from the Packer post-processor (`ah-vm-image-templates`) after the
//! produced image is mounted; the CLI walks the mountpoint and exits non-zero
//! if any forbidden credential artefact is detected (see crate docs for the
//! list). It also supports scanning an OCI container-disk layer tarball via
//! `--oci-layer`.

// This is a CLI binary invoked from Packer's post-processor. Findings and
// errors are emitted on stderr by design — the post-processor parses them
// directly — and there is no structured tracing subscriber wired up.
// Therefore the disallowed-methods lint against eprintln does not apply here.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::process::ExitCode;

use ah_image_credential_guard::{
    CredentialArtifact, GuardError, scan_mounted_image, scan_oci_layer_archive,
};
use clap::{Parser, Subcommand};
use serde::Serialize;

#[derive(Debug, Parser)]
#[command(
    name = "ah-image-credential-guard",
    version,
    about = "Refuse cloud-VM base images that ship baked-in credentials (BI4 — Cloud-VM-Bootstrap-Wire)."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Scan a mounted-image filesystem root.
    Scan {
        /// Path to the mounted-image filesystem root (e.g. the mountpoint of
        /// the produced AMI / qcow2 / VMDK / …).
        ///
        /// Mutually exclusive with `--oci-layer`.
        mount_root: Option<PathBuf>,

        /// Scan an OCI container-disk layer tarball instead. The archive is
        /// extracted into a tempdir and the resulting tree is scanned.
        #[arg(long)]
        oci_layer: Option<PathBuf>,
    },
}

#[derive(Debug, Serialize)]
struct ErrorReport<'a> {
    error: &'a str,
    artifacts: &'a [CredentialArtifact],
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Scan {
            mount_root,
            oci_layer,
        } => run_scan(mount_root, oci_layer),
    }
}

fn run_scan(mount_root: Option<PathBuf>, oci_layer: Option<PathBuf>) -> ExitCode {
    let findings = match (mount_root, oci_layer) {
        (Some(_), Some(_)) => {
            eprintln!("error: --oci-layer is mutually exclusive with the mount-root positional");
            return ExitCode::from(2);
        }
        (None, None) => {
            eprintln!("error: pass either a mount-root path or --oci-layer <archive>");
            return ExitCode::from(2);
        }
        (Some(root), None) => scan_mounted_image(&root),
        (None, Some(archive)) => scan_oci_layer_archive(&archive),
    };

    match findings {
        Ok(items) if items.is_empty() => ExitCode::SUCCESS,
        Ok(items) => emit_findings(&items),
        Err(err) => emit_scan_error(err),
    }
}

fn emit_findings(items: &[CredentialArtifact]) -> ExitCode {
    let report = ErrorReport {
        error: "baked_credential_detected",
        artifacts: items,
    };
    // `serde_json::to_string_pretty` cannot fail for this fixed schema, but
    // we still bubble the unlikely error rather than unwrap.
    match serde_json::to_string_pretty(&report) {
        Ok(json) => {
            eprintln!("{json}");
            for item in items {
                eprintln!(
                    "offending: kind={} path={}",
                    item.kind(),
                    item.path().display()
                );
            }
        }
        Err(err) => {
            eprintln!("baked_credential_detected (failed to serialise report: {err})");
            for item in items {
                eprintln!(
                    "offending: kind={} path={}",
                    item.kind(),
                    item.path().display()
                );
            }
        }
    }
    ExitCode::from(1)
}

fn emit_scan_error(err: GuardError) -> ExitCode {
    eprintln!("scan_failed: {err}");
    ExitCode::from(2)
}
