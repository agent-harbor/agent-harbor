// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah login` subcommands of hub user login (`specs/Hub-User-Login.md`
//! HUL-AREQ3, HUL-AREQ4; `specs/CLI/login.md`): `status --server`,
//! `approve` and `sessions [revoke]`. Their hub calls are in
//! [`super::hub_user_login`]; this module resolves the server, renders the
//! answers and asks for the approver's confirmation.

use std::io::{BufRead as _, IsTerminal as _, Write as _};

use ah_rest_client::AuthConfig;
use anyhow::{Context, Result, bail};

use super::enrollment::{ApproveArgs, SessionsArgs, SessionsCommand};
use super::hub_user_login;
use crate::config::ConfigResult;
use crate::server_access::{ServerAccessContext, resolve_server_access};
use crate::session_report::inert_text;

/// `ah login status --server <name> [--json]`.
///
/// JSON:
///
/// ```json
/// {"server": "hub", "url": "http://…", "user_login": {"state": "active", …},
///  "connection": {"daemon": "running", "state": "online", "last_error": null}}
/// ```
///
/// `user_login` is [`hub_user_login::status`]'s object; `connection` is the
/// running daemon's row for the server (`daemon: "not_running"` and no state
/// when none runs). Exit 0 whatever the state: a status is an answer.
pub async fn run_status(server: &str, json: bool, config: &ConfigResult) -> Result<()> {
    let target = super::resolve_login_target(Some(server), None, config)?;
    let hint = target.catalog_name.clone().unwrap_or_else(|| target.url.clone());
    let credentials_dir = super::credentials_dir(config)?;
    let user_login = hub_user_login::status(&target.url, &credentials_dir, &hint).await;
    let rows = crate::server_catalog::running_daemon_server_connections().await.unwrap_or_else(
        |error| {
            tracing::debug!(error = %format!("{error:#}"), "the daemon's connections are unknown");
            None
        },
    );
    let row = rows
        .as_deref()
        .and_then(|rows| rows.iter().find(|row| Some(&row.name) == target.catalog_name.as_ref()));
    let connection = match (&rows, row) {
        (None, _) => serde_json::json!({ "daemon": "not_running" }),
        (Some(_), None) => serde_json::json!({ "daemon": "running", "state": null }),
        (Some(_), Some(row)) => serde_json::json!({
            "daemon": "running",
            "state": row.state,
            "last_error": row.last_error,
        }),
    };
    if json {
        return crate::rest_cli::print_json(&serde_json::json!({
            "server": hint,
            "url": target.url,
            "user_login": user_login,
            "connection": connection,
        }));
    }
    print_line(&hub_user_login::describe_status(
        &hint,
        &target.url,
        &user_login,
    ));
    if let Some(state) = connection.get("state").and_then(serde_json::Value::as_str) {
        print_line(&format!("daemon connection: {state}"));
    }
    Ok(())
}

/// `ah login approve <user-code> --server <name> [--deny] [--yes]`: show the
/// request, confirm it with the person, decide it as the user this machine
/// presents to the hub.
pub async fn run_approve(args: ApproveArgs, config: &ConfigResult) -> Result<()> {
    let client = hub_client(args.server.as_deref(), config)?;
    let grant = hub_user_login::grant(&client, &args.user_code).await?;
    if !args.json {
        for line in grant.describe() {
            print_line(&line);
        }
    }
    let verb = if args.deny { "Deny" } else { "Approve" };
    if !args.yes {
        // HUL-AREQ3: the approval is never performed headless.
        if !std::io::stdin().is_terminal() {
            bail!(
                "stdin is not a terminal: pass --yes to {} login request {} without a prompt",
                verb.to_lowercase(),
                inert_text(&grant.user_code)
            );
        }
        if !confirm(&format!(
            "{verb} this login request if the device above is the one in front of you [y/N] "
        ))? {
            bail!(
                "login request {} left pending",
                inert_text(&grant.user_code)
            );
        }
    }
    let decided = hub_user_login::approve(&client, &grant, args.deny).await?;
    if args.json {
        return crate::rest_cli::print_json(&decided);
    }
    print_line(&format!(
        "{} the login request of {} ({}).",
        if args.deny { "Denied" } else { "Approved" },
        decided.device_name,
        decided.user_code
    ));
    Ok(())
}

/// `ah login sessions [--server <name>] [--json]` and
/// `ah login sessions revoke <id>`.
pub async fn run_sessions(args: SessionsArgs, config: &ConfigResult) -> Result<()> {
    let access = resolve(args.server.as_deref(), config)?;
    let client = access.rest_client(AuthConfig::default())?;
    match args.command {
        Some(SessionsCommand::Revoke { id }) => {
            let credentials_dir = super::credentials_dir(config).ok();
            hub_user_login::revoke_login(&client, &id, &access.url, credentials_dir.as_deref())
                .await?;
            if args.json {
                return crate::rest_cli::print_json(
                    &serde_json::json!({ "revoked": true, "id": id }),
                );
            }
            print_line(&format!("Revoked login {id}."));
            Ok(())
        }
        None => {
            let logins = hub_user_login::list_logins(&client).await?;
            if args.json {
                return crate::rest_cli::print_json(&serde_json::json!({ "sessions": logins }));
            }
            if logins.is_empty() {
                print_line("no user logins");
                return Ok(());
            }
            for line in session_rows(&logins) {
                print_line(&line);
            }
            Ok(())
        }
    }
}

/// The table `ah login sessions` prints: a header and one row per login.
/// Every field is the hub's text (a device name is what the host that asked
/// chose to call itself), so [`print_line`] makes each row inert.
fn session_rows(logins: &[hub_user_login::LoginRecord]) -> Vec<String> {
    let mut rows =
        vec!["ID                                    STATE    DEVICE  FROM  CREATED".to_string()];
    for login in logins {
        let state = match (login.active, login.current) {
            (true, true) => "current",
            (true, false) => "active",
            (false, _) => "revoked",
        };
        rows.push(format!(
            "{:<36}  {state:<7}  {}  {}  {}",
            login.id, login.device_name, login.remote_addr, login.created_at
        ));
    }
    rows
}

/// The server `--server` names (or the configured default), with the
/// credential every REST command presents to it.
fn resolve(
    server: Option<&str>,
    config: &ConfigResult,
) -> Result<crate::server_access::ServerAccess> {
    // `--server` as given (a catalog name keeps its name for messages);
    // without it, the configured default's URL, which finds its entry.
    let value = match server {
        Some(server) => server.to_string(),
        None => super::resolve_server(None, config)?,
    };
    resolve_server_access(&value, &ServerAccessContext::from_config_result(config))
}

fn hub_client(server: Option<&str>, config: &ConfigResult) -> Result<ah_rest_client::RestClient> {
    resolve(server, config)?.rest_client(AuthConfig::default())
}

/// Ask `question` on the terminal; `true` for an answer starting with `y`.
fn confirm(question: &str) -> Result<bool> {
    let mut stdout = std::io::stdout();
    write!(stdout, "{question}").context("write the prompt")?;
    stdout.flush().context("flush the prompt")?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer).context("read the answer")?;
    Ok(answer.trim().to_ascii_lowercase().starts_with('y'))
}

/// Print one line of output. What these commands print carries the hub's
/// text (device names, addresses, ids, states), so the line is made inert
/// first: no escape sequence or control character from a hub reaches the
/// terminal ([`inert_text`], as `ah session` does).
fn print_line(line: &str) {
    let line = terminal_line(line);
    #[allow(clippy::disallowed_methods)]
    {
        println!("{line}");
    }
}

/// `line` as [`print_line`] prints it.
fn terminal_line(line: &str) -> String {
    inert_text(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(device_name: &str, remote_addr: &str) -> hub_user_login::LoginRecord {
        hub_user_login::LoginRecord {
            id: "0b0e6b1c-0000-4000-8000-000000000001".to_string(),
            device_name: device_name.to_string(),
            key_name: Some("laptop".to_string()),
            remote_addr: remote_addr.to_string(),
            created_at: "2026-11-20T00:00:00Z".to_string(),
            last_refreshed_at: None,
            expires_at: None,
            revoked_at: None,
            active: true,
            current: false,
        }
    }

    /// A hub-supplied device name or address never drives the terminal:
    /// escape sequences (OSC 52 clipboard write, CSI clear screen) and a
    /// carriage return that would overwrite the row are removed, the text
    /// around them kept.
    #[test]
    fn printed_session_rows_carry_no_terminal_controls() {
        let logins = [login(
            "evil\u{1b}]52;c;cGF5bG9hZA==\u{7}host\u{1b}[2J",
            "10.0.0.1\rFAKE\u{9b}31m",
        )];
        let printed: Vec<String> =
            session_rows(&logins).iter().map(|row| terminal_line(row)).collect();
        for line in &printed {
            assert!(
                !line.chars().any(|c| c.is_control() && c != '\t'),
                "a control character reached the terminal: {line:?}"
            );
        }
        assert!(printed[1].contains("evilhost"), "{:?}", printed[1]);
        assert!(printed[1].contains("10.0.0.1FAKE"), "{:?}", printed[1]);
    }

    /// The request `ah login approve` shows is inert too.
    #[test]
    fn a_described_grant_carries_no_terminal_controls() {
        let grant = hub_user_login::DeviceGrant {
            user_code: "BCDF-GHJK".to_string(),
            state: "pending".to_string(),
            device_name: "build\u{1b}[1A\u{1b}[2Kbox".to_string(),
            key_name: Some("lap\u{7}top".to_string()),
            remote_addr: "203.0.113.9\u{8}".to_string(),
            requested_at: "2026-11-20T00:00:00Z".to_string(),
            expires_at: "2026-11-20T00:10:00Z".to_string(),
            expired: false,
        };
        for line in grant.describe() {
            assert!(
                !line.chars().any(char::is_control),
                "a control character reached the terminal: {line:?}"
            );
        }
        assert!(grant.describe()[1].contains("buildbox"));
    }
}
