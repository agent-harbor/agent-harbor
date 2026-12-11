// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client side of the SDS13 experiments, run by the tests as a separate
//! process: once from a pinned `/nix/store` path (standing in for an Agent
//! Harbor binary) and once from a copy at a user-writable path (standing in
//! for a same-user process that is not one). The bytes are the same; only the
//! file the kernel runs differs, which is exactly what the custodian judges.
//!
//! Modes (Linux):
//!
//! * `request <socket> <hex message>`: ask the custodian for a MAC and print
//!   its response line.
//! * `fetch <socket> <id>`: ask the custody service to fetch content entry
//!   `id` and print its response line (SDS21: a budgeted, masked query).
//! * `request-on-stdin <socket> <hex message>`: connect, print `CONNECTED`,
//!   wait for a line on stdin, then ask. Lets a test change the process's
//!   situation (delete its executable) between start and request.
//! * `ss-store <attribute> <value> <label>`: store the secret read from stdin
//!   in the Secret Service on `DBUS_SESSION_BUS_ADDRESS`.
//! * `ss-read <attribute> <value>`: read that item without unlocking
//!   anything; prints `READ sha256=<hex>`, `LOCKED` or `NOTFOUND`, never the
//!   secret.
//!
//! Output goes to stdout with one result line; failures go to stderr with a
//! non-zero exit status.

use std::io::Write as _;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(line) => {
            let mut stdout = std::io::stdout().lock();
            if writeln!(stdout, "{line}").and_then(|()| stdout.flush()).is_err() {
                return ExitCode::from(3);
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "ah-key-custody-probe: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(target_os = "linux")]
fn run(args: &[String]) -> Result<String, String> {
    use ah_key_custody::Request;
    use ah_key_custody::linux::Client;
    use ah_key_custody::linux::secret_service::{self, ReadOutcome};
    use sha2::Digest as _;
    use std::io::{BufRead as _, Read as _};
    use std::path::Path;

    let request_of = |hex_message: &str| {
        hex::decode(hex_message)
            .map(Request::Mac)
            .map_err(|_| "the message is not hex".to_string())
    };
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["request", socket, message] => {
            let request = request_of(message)?;
            let mut client =
                Client::connect(Path::new(socket)).map_err(|error| error.to_string())?;
            let response = client.request(&request).map_err(|error| error.to_string())?;
            Ok(response.encode())
        }
        ["line", socket, line] => {
            // Any request line, decision requests included (APR-AREQ14).
            let request = Request::parse(line)?;
            let mut client =
                Client::connect(Path::new(socket)).map_err(|error| error.to_string())?;
            let response = client.request(&request).map_err(|error| error.to_string())?;
            Ok(response.encode())
        }
        ["fetch", socket, id] => {
            let id = id.parse::<u64>().map_err(|_| "the id is not a number".to_string())?;
            let mut client =
                Client::connect(Path::new(socket)).map_err(|error| error.to_string())?;
            let response =
                client.request(&Request::Fetch(id)).map_err(|error| error.to_string())?;
            Ok(response.encode())
        }
        ["request-on-stdin", socket, message] => {
            let request = request_of(message)?;
            let mut client =
                Client::connect(Path::new(socket)).map_err(|error| error.to_string())?;
            {
                let mut stdout = std::io::stdout().lock();
                writeln!(stdout, "CONNECTED")
                    .and_then(|()| stdout.flush())
                    .map_err(|error| error.to_string())?;
            }
            let mut go = String::new();
            std::io::stdin().lock().read_line(&mut go).map_err(|error| error.to_string())?;
            let response = client.request(&request).map_err(|error| error.to_string())?;
            Ok(response.encode())
        }
        ["ss-store", attribute, value, label] => {
            let mut secret = zeroize::Zeroizing::new(Vec::new());
            std::io::stdin().read_to_end(&mut secret).map_err(|error| error.to_string())?;
            secret_service::store(&[(attribute, value)], label, &secret)?;
            Ok("STORED".to_string())
        }
        ["ss-read", attribute, value] => match secret_service::read(&[(attribute, value)])? {
            ReadOutcome::Read(secret) => Ok(format!(
                "READ sha256={}",
                hex::encode(sha2::Sha256::digest(secret.as_slice()))
            )),
            ReadOutcome::LockedOnly => Ok("LOCKED".to_string()),
            ReadOutcome::NotFound => Ok("NOTFOUND".to_string()),
        },
        _ => Err(format!("unknown mode {args:?}")),
    }
}

#[cfg(not(target_os = "linux"))]
fn run(args: &[String]) -> Result<String, String> {
    // The macOS and Windows experiments are design notes in
    // specs/Sensitive-Store-Key-Custody.md for now (SDS22, SDS23).
    Err(format!(
        "no experiment modes on this platform yet ({args:?})"
    ))
}
