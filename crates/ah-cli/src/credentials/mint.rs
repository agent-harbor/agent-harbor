// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials mint` — mint a long-lived issued token through an
//! already-authenticated browser and seal it in the vault (CM1).
//!
//! For Claude this orchestrates the provider's own mint CLI (`claude
//! setup-token`), which brings its own browser/OAuth handling — so AH does not
//! need to drive the browser itself. AH wraps it: run → capture the minted
//! `CLAUDE_CODE_OAUTH_TOKEN` → seal it as a shared `LongLivedIssuedToken` in the
//! local vault (and, later, sync it to a remote server). See
//! `specs/Credential-Minting-and-Sync.md`.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use ah_credentials::{CapturedCredential, CredentialsConfig, store_shared_setup_token};
use anyhow::{Context, Result, bail};
use chrono::Utc;

/// Approximate lifetime stamped on a freshly minted Claude setup-token (the real
/// expiry is embedded in the token; this metadata just drives refresh urgency).
const CLAUDE_SETUP_TOKEN_APPROX_DAYS: i64 = 365;

/// Resolve the vault passphrase: explicit flag → `AH_VAULT_PASSPHRASE` → prompt.
fn resolve_vault_passphrase(provided: Option<String>) -> Result<String> {
    if let Some(p) = provided {
        return Ok(p);
    }
    if let Ok(v) = std::env::var("AH_VAULT_PASSPHRASE") {
        if !v.is_empty() {
            return Ok(v);
        }
    }
    eprint!("Vault passphrase: ");
    std::io::stderr().flush()?;
    let mut buf = String::new();
    std::io::stdin().read_line(&mut buf)?;
    let pass = buf.trim_end_matches(['\n', '\r']).to_string();
    if pass.is_empty() {
        bail!("no vault passphrase provided");
    }
    Ok(pass)
}

/// Best-effort extraction of an Anthropic token (`sk-ant-…`) from captured CLI
/// output. Returns the longest plausible match (tokens are long; stray `sk-ant-`
/// mentions in prose are short). `None` when nothing token-shaped is found.
fn extract_anthropic_token(output: &str) -> Option<String> {
    const NEEDLE: &str = "sk-ant-";
    let mut best: Option<String> = None;
    let mut search_from = 0usize;
    while let Some(rel) = output[search_from..].find(NEEDLE) {
        let start = search_from + rel;
        let tok: String = output[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if tok.len() >= 20 && best.as_ref().map(|b| tok.len() > b.len()).unwrap_or(true) {
            best = Some(tok.clone());
        }
        search_from = start + NEEDLE.len();
    }
    best
}

/// Run `claude setup-token` interactively, teeing its stdout so the user sees the
/// consent URL / instructions while we also capture the minted token. stdin and
/// stderr are inherited so the interactive flow works normally.
fn run_claude_setup_token(claude_bin: &str) -> Result<String> {
    let mut child = Command::new(claude_bin)
        .arg("setup-token")
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "failed to launch `{claude_bin} setup-token` (is Claude Code installed and on PATH? \
                 override with --claude-bin)"
            )
        })?;

    let mut captured = String::new();
    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let line = line?;
            println!("{line}"); // tee to the user
            captured.push_str(&line);
            captured.push('\n');
        }
    }
    let status = child.wait().context("waiting for `claude setup-token`")?;
    if !status.success() {
        bail!("`claude setup-token` exited with {status}");
    }
    Ok(captured)
}

/// `ah credentials mint` entry point.
pub async fn run_mint(
    config: &CredentialsConfig,
    provider: &str,
    account: &str,
    vault_passphrase: Option<String>,
    claude_bin: &str,
    token_stdin: bool,
) -> Result<()> {
    if !provider.eq_ignore_ascii_case("claude") {
        bail!(
            "`ah credentials mint` currently supports --provider claude only (got '{provider}'). \
             Other providers are tracked as later milestones in \
             specs/Credential-Minting-and-Sync.md."
        );
    }

    // Obtain the minted token: either read one the user already minted (stdin —
    // the fully-deterministic path), or orchestrate `claude setup-token`.
    let token = if token_stdin {
        eprintln!("Reading a pre-minted setup token from stdin…");
        let mut buf = String::new();
        std::io::stdin().read_line(&mut buf)?;
        let t = buf.trim().to_string();
        if t.is_empty() {
            bail!("no token provided on stdin");
        }
        t
    } else {
        eprintln!(
            "Minting a long-lived Claude setup-token via `{claude_bin} setup-token`.\n\
             Complete the consent in the browser it opens (your already-authenticated\n\
             session approves it). The token will be captured and sealed in the vault."
        );
        let output = run_claude_setup_token(claude_bin)?;
        match extract_anthropic_token(&output) {
            Some(t) => t,
            None => {
                // The CLI's output format changed or the token wasn't on stdout;
                // fall back to an explicit paste so we never silently fail.
                eprint!("Could not auto-detect the token in the output. Paste it here: ");
                std::io::stderr().flush()?;
                let mut buf = String::new();
                std::io::stdin().read_line(&mut buf)?;
                let t = buf.trim().to_string();
                if t.is_empty() {
                    bail!("no token captured from `claude setup-token` and none pasted");
                }
                t
            }
        }
    };

    let expires_at = (Utc::now() + chrono::Duration::days(CLAUDE_SETUP_TOKEN_APPROX_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let captured = CapturedCredential {
        provider: "claude".to_string(),
        access_token: token,
        expires_at: Some(expires_at),
        mint_count: None,
    };

    let passphrase = resolve_vault_passphrase(vault_passphrase)?;
    let path = store_shared_setup_token(config, account, &captured, &passphrase)
        .await
        .context("sealing the minted setup-token into the vault")?;

    println!(
        "✓ Minted and vaulted a Claude setup-token for account '{account}' \
         (LongLivedIssuedToken, shared) at {}",
        path.display()
    );
    println!(
        "  This is a fleet-wide credential; sync it to a remote server with \
         `ah credentials push --server <url>` (CM2) to use it on all executors."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_the_longest_anthropic_token() {
        let out = "Here is your token:\nsk-ant-oat01-abcdEFGH1234_long-token-value-xyz\nDone (mentions sk-ant- in prose).";
        let t = extract_anthropic_token(out).expect("token");
        assert!(t.starts_with("sk-ant-oat01-"));
        assert!(t.len() > 20);
    }

    #[test]
    fn returns_none_when_no_token() {
        assert!(extract_anthropic_token("no token here, just prose").is_none());
        // A bare short "sk-ant-" mention is not a token.
        assert!(extract_anthropic_token("see the sk-ant- prefix docs").is_none());
    }
}
