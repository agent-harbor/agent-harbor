// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-url-handler`: see the library's documentation.
//!
//! ```text
//! ah-url-handler <agent-harbor://…>        open a link (what the OS runs)
//! ah-url-handler register [--force]        make this the user's handler
//! ah-url-handler unregister                remove what register made
//! ah-url-handler status                    say which application handles links
//! ```
//!
//! On macOS, started by Launch Services from the helper bundle with no
//! argument, it waits for the link's Apple event instead.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ah_url_handler::{handoff, notify, register};

const USAGE: &str =
    "usage: ah-url-handler <agent-harbor://…> | register [--force] | unregister | status";

/// Hand one link to `ah open`; log it and show a notice when it opened
/// nothing. Returns whether something opened.
fn open(url: &str) -> bool {
    let own = std::env::current_exe().unwrap_or_default();
    let ah = handoff::find_ah(&own, recorded_ah(&own), std::env::var_os("PATH"));
    let answer = match ah {
        Some(ah) => handoff::run_ah_open(&ah, url).unwrap_or(handoff::Answer {
            success: false,
            line: None,
        }),
        None => handoff::Answer {
            success: false,
            line: None,
        },
    };
    handoff::log_answer(&answer);
    match handoff::notice_for(&answer) {
        None => true,
        Some(notice) => {
            notify::show(&notice);
            false
        }
    }
}

/// The `ah` the macOS helper bundle recorded at registration, when `own` runs
/// from one (`Contents/MacOS/ah-url-handler`).
fn recorded_ah(own: &Path) -> Option<PathBuf> {
    let contents = own.parent()?.parent()?;
    register::macos::recorded_ah(contents)
}

/// The `ah` to record when registering: the one this handler would run now.
fn ah_to_record(own: &Path) -> Option<PathBuf> {
    handoff::find_ah(own, None, std::env::var_os("PATH")).and_then(|ah| ah.canonicalize().ok())
}

fn report(result: Result<String, String>) -> ExitCode {
    match result {
        Ok(done) => {
            let _ = writeln!(std::io::stdout(), "{done}");
            ExitCode::SUCCESS
        }
        Err(why) => {
            let _ = writeln!(std::io::stderr(), "ah-url-handler: {why}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let own = std::env::current_exe().and_then(|exe| exe.canonicalize()).unwrap_or_default();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [url] if url.to_ascii_lowercase().starts_with("agent-harbor:") => {
            if open(url) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        ["register"] => report(register::register(
            &own,
            ah_to_record(&own).as_deref(),
            false,
        )),
        ["register", "--force"] => report(register::register(
            &own,
            ah_to_record(&own).as_deref(),
            true,
        )),
        ["unregister"] => report(register::unregister()),
        ["status"] => report(register::status().map(|handler| handler.describe())),
        #[cfg(target_os = "macos")]
        [] => {
            ah_url_handler::macos_events::run(|url| {
                open(url);
            });
            ExitCode::SUCCESS
        }
        _ => {
            let _ = writeln!(std::io::stderr(), "{USAGE}");
            ExitCode::from(2)
        }
    }
}
