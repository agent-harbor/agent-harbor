// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Static-mode overlay and blacklist E2E tests, driven through `sbx-helper`.
//!
//! Every check is fail-closed (a sandbox that cannot start is a failure, not
//! a skip) and paired with a host control that proves the probe observes the
//! breach when there is no sandbox:
//!
//! 1. `--blacklist <dir>` hides a directory's contents, and `--blacklist
//!    <file>` a single file (control: the host reads the secret);
//! 2. `--overlay <dir>` makes the directory writable for the sandbox while the
//!    host copy stays unchanged (control: the same write on the host lands);
//! 3. without an overlay the same directory is sealed read-only in static
//!    mode (agent-harbor#589).
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1. Scratch data
//! lives under `<target>/tmp`, not `/tmp`: the sandbox mounts a private `/tmp`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tracing::{error, info};

struct Bins {
    helper: PathBuf,
    blacklist_tester: PathBuf,
    overlay_writer: PathBuf,
}

fn sibling(name: &str) -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let path = exe.parent().map(|d| d.join(name)).unwrap_or_else(|| PathBuf::from(name));
    anyhow::ensure!(
        path.is_file(),
        "required helper binary missing: {}",
        path.display()
    );
    Ok(path)
}

fn scratch() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let target = exe.parent().and_then(Path::parent).unwrap_or(Path::new("."));
    let dir = target.join("tmp").join(format!("overlay-enforcement-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn sbx_static(
    bins: &Bins,
    flags: &[&str],
    program: &Path,
    args: &[&str],
) -> anyhow::Result<std::process::ExitStatus> {
    Ok(Command::new(&bins.helper)
        .arg("--static-mode")
        .args(flags)
        .arg("--")
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .status()?)
}

fn blacklist_hides(bins: &Bins, root: &Path) -> anyhow::Result<()> {
    let dir = root.join("secret-dir");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("key");
    let lone = root.join("secret-file");
    let secret = format!("secret-{}", std::process::id());
    std::fs::write(&file, &secret)?;
    std::fs::write(&lone, &secret)?;
    for (target, blacklist) in [(&file, &dir), (&lone, &lone)] {
        let t = target.to_string_lossy().to_string();
        let control = Command::new(&bins.blacklist_tester)
            .args([t.as_str(), secret.as_str()])
            .status()?;
        anyhow::ensure!(
            control.code() == Some(1),
            "control: the host cannot read {t}"
        );
        let b = blacklist.to_string_lossy().to_string();
        let status = sbx_static(
            bins,
            &["--blacklist", &b],
            &bins.blacklist_tester,
            &[&t, &secret],
        )?;
        anyhow::ensure!(
            status.success(),
            "blacklisted {b} still exposes {t}: {status}"
        );
    }
    anyhow::ensure!(
        std::fs::read_to_string(&file)? == secret,
        "blacklisted file modified on the host"
    );
    Ok(())
}

fn overlay_isolates_writes(bins: &Bins, root: &Path) -> anyhow::Result<()> {
    let dir = root.join("overlay-dir");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("data");
    std::fs::write(&file, "original")?;
    let f = file.to_string_lossy().to_string();
    let d = dir.to_string_lossy().to_string();

    let status = sbx_static(
        bins,
        &["--overlay", &d],
        &bins.overlay_writer,
        &[&f, "sandboxed"],
    )?;
    anyhow::ensure!(
        status.success(),
        "overlay write not visible inside the sandbox: {status}"
    );
    anyhow::ensure!(
        std::fs::read_to_string(&file)? == "original",
        "overlay write reached the host"
    );

    let sealed = sbx_static(bins, &[], &bins.overlay_writer, &[&f, "sealed"])?;
    anyhow::ensure!(
        sealed.code() == Some(1),
        "static mode left {d} writable without an overlay: {sealed}"
    );
    anyhow::ensure!(
        std::fs::read_to_string(&file)? == "original",
        "sealed write reached the host"
    );

    let control = Command::new(&bins.overlay_writer).args([f.as_str(), "host"]).status()?;
    anyhow::ensure!(
        control.success(),
        "control: the writer cannot write on the host"
    );
    anyhow::ensure!(
        std::fs::read_to_string(&file)? == "host",
        "control write did not land"
    );
    Ok(())
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let bins = Bins {
        helper: sibling("sbx-helper")?,
        blacklist_tester: sibling("blacklist_tester")?,
        overlay_writer: sibling("overlay_writer")?,
    };
    let root = scratch()?;
    let results = [
        ("blacklist_hides", blacklist_hides(&bins, &root)),
        (
            "overlay_isolates_writes",
            overlay_isolates_writes(&bins, &root),
        ),
    ];
    let _ = std::fs::remove_dir_all(&root);
    let mut failed = 0;
    for (name, result) in &results {
        match result {
            Ok(()) => info!(test = name, "PASS"),
            Err(e) => {
                error!(test = name, error = %e, "FAIL");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        std::process::exit(1);
    }
    info!("all overlay enforcement tests passed");
    Ok(())
}
