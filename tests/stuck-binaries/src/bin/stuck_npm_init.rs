// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: npm init without -y flag simulation.
//!
//! This binary simulates the interactive prompts from `npm init` when run
//! without the `-y` (yes to all) flag. This is a common mistake agents make
//! when trying to initialize Node.js projects.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::Interactive`.
//!
//! # Expected Anti-Halting Behavior
//!
//! When detected:
//! 1. Process should be moved to background
//! 2. Agent should receive feedback with clear recommendation: use `npm init -y`
//! 3. Feedback should explain the difference between interactive and non-interactive modes
//!
//! # Real-World Context
//!
//! Many CLI tools have interactive and non-interactive modes:
//! - `npm init` vs `npm init -y`
//! - `yarn init` vs `yarn init -y`
//! - `cargo init` (typically non-interactive)
//! - `git commit` vs `git commit -m "msg"`
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `read(0, ...)` - reading from stdin
//! - Output shows typical npm init prompts

use ah_hang_diag_fixtures::signal_ready;
use std::io::{self, Read, Write};

fn main() {
    // Simulate npm init's initial output and prompt
    // This mimics the actual npm init behavior
    let output = r#"This utility will walk you through creating a package.json file.
It only covers the most common items, and tries to guess sensible defaults.

See `npm help init` for definitive documentation on these fields
and exactly what they do.

Use `npm install <pkg>` afterwards to install a package and
save it as a dependency in the package.json file.

Press ^C at any time to quit.
package name: (my-project) "#;

    let _ = io::stdout().write_all(output.as_bytes());
    let _ = io::stdout().flush();

    // Signal that we're about to enter the blocked state
    signal_ready();

    // Block waiting for the package name input
    let mut buffer = [0u8; 256];
    let _ = io::stdin().read(&mut buffer);
}
