// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_background::{Tier1Config, Tier1Mode};
#[cfg(target_os = "linux")]
use anyhow::Context as _;
use std::io::Write as _;

fn main() -> anyhow::Result<()> {
    let config = Tier1Config::from_args_and_env(std::env::args_os())?;
    // `ah-background quit` reports through its exit status (0 asked, 3 no
    // instance), which `run` cannot return.
    if config.mode == Tier1Mode::Quit {
        let outcome = ah_background::quit_request::request_quit()?;
        let _ = writeln!(std::io::stderr(), "{}", outcome.message());
        std::process::exit(outcome.exit_code());
    }
    // Slint polls its Linux appearance watcher on the main UI thread. Our
    // ashpd/notify-rust features select zbus's Tokio backend, so that thread
    // needs an entered runtime while the native event loop runs. One worker
    // drives the I/O without moving Slint off the main thread or creating a
    // worker per host CPU. The guard drops before its owning runtime.
    #[cfg(target_os = "linux")]
    let io_runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("ah-background-io")
        .enable_all()
        .build()
        .context("failed to create the Linux background I/O runtime")?;
    #[cfg(target_os = "linux")]
    let _io_context = io_runtime.enter();
    ah_background::run(config)
}
