// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The committed `l10n/key-vectors.toml` and `l10n/pseudo-vectors.toml` are
//! exactly what their independent reference, `l10n/tools/l10n_vectors.py`,
//! writes (`--check`), so neither a hook nor a hand edit can change the
//! vectors the Rust and TypeScript runtimes are checked against.

use std::path::Path;
use std::process::Command;

use ah_process_output::ReliableOutput as _;

#[test]
fn ah_l10n_vector_files_are_current() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new("python3")
        .args(["-I", "l10n/tools/l10n_vectors.py", "--check"])
        .current_dir(&root)
        .reliable_output()
        .expect("python3 runs");
    assert!(
        output.status.success(),
        "stale vector files: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
