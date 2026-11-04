// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server set-password`: the password the hub's WebUI signs in with
//! (`specs/Self-Hosted-Fleet.md` §3.9, step 2a).
//!
//! The password is read from the first line of `--password-file`, from the
//! terminal with echo off (asked twice), or from standard input when that is
//! not a terminal. It is never read from an argument or an environment
//! variable, so it cannot reach the process list, a shell history or a
//! child process's environment. Only its Argon2id hash is written
//! ([`ah_rest_server::webui_password`]).

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::Args;

use crate::data_access_cmd::read_passphrase;

/// Arguments of `ah server set-password`.
#[derive(Args, Debug, Clone)]
pub struct SetPasswordArgs {
    /// Read the password from the first line of this file instead of the terminal
    /// or standard input.
    #[arg(long, value_name = "PATH")]
    pub password_file: Option<PathBuf>,
}

impl SetPasswordArgs {
    /// Read the password, check it, and store its hash beside the daemon
    /// database, where the running hub reads it at each sign-in.
    #[allow(clippy::disallowed_methods)] // user-facing prompts and results (specs/Logging-Guidelines.md)
    pub fn run(self) -> Result<()> {
        let daemon_database = ah_server::recorder::default_daemon_db_path();
        let path = ah_rest_server::webui_password::password_file_beside(&daemon_database);

        let password = read_passphrase(self.password_file.as_deref(), "New WebUI password")?;
        if self.password_file.is_none() && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            let repeated = read_passphrase(None, "Repeat the new WebUI password")?;
            if *password != *repeated {
                bail!("the two passwords do not match; the WebUI password was not changed");
            }
        }

        ah_rest_server::webui_password::WebuiPasswordStore::new(Some(path.clone()))
            .set(&password)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        println!(
            "The WebUI password is set. Its hash is in {}.",
            path.display()
        );
        Ok(())
    }
}
