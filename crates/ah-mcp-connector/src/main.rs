// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-mcp-connector <connector> --mode <read-only|write-gated>`: serve one
//! built-in Department SaaS connector as a stdio MCP server. Everything is in
//! the library ([`ah_mcp_connector::cli::run`]); this only wires the process's
//! arguments, environment and stdio to it and turns an error into an exit
//! status. Stdout carries protocol messages only; a failure is reported on
//! stderr.

use std::io::Write as _;
use std::process::ExitCode;

use ah_mcp_connector::HttpClientConfig;
use ah_mcp_connector::cli::{self, CliError};

fn main() -> ExitCode {
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // `writeln!` to the locked stderr, not `eprintln!` (the workspace
            // reserves the print macros, specs/Logging-Guidelines.md); a
            // failed write to stderr leaves nothing better to do.
            let _ = writeln!(std::io::stderr().lock(), "ah-mcp-connector: {error}");
            ExitCode::from(error.exit_code())
        }
    }
}

fn serve() -> Result<(), CliError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| CliError::Serve(error.into()))?;
    runtime.block_on(async {
        let http = HttpClientConfig::from_env()?;
        let approved = cli::approved_call_from_env()?;
        let stdin = tokio::io::BufReader::new(tokio::io::stdin());
        cli::run(
            std::env::args_os().skip(1),
            http,
            approved,
            stdin,
            tokio::io::stdout(),
        )
        .await
    })
}
