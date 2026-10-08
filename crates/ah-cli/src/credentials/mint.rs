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
//!
//! Output discipline (`specs/Logging-Guidelines.md`, "CLI User Interface
//! Output"): everything this command shows the user is UI, not logging, so it is
//! written through explicit `stdout`/`stderr` handles rather than the
//! `print!`-family macros the workspace `clippy.toml` disallows. stdout carries
//! the command's result (and the tee of `claude setup-token`'s own stdout);
//! prompts and progress go to stderr. Write failures are propagated instead of
//! panicking the way `println!` does on a closed pipe.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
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
    let line = prompt_line(
        "Vault passphrase: ",
        &mut std::io::stdin().lock(),
        &mut std::io::stderr(),
    )?;
    let pass = line.trim_end_matches(['\n', '\r']).to_string();
    if pass.is_empty() {
        bail!("no vault passphrase provided");
    }
    Ok(pass)
}

/// Write `prompt` (no trailing newline) to `out`, flush it so the user sees it
/// before we block, then read one line from `input`. The line is returned raw
/// (including its terminator, if any); callers apply their own trimming.
fn prompt_line(prompt: &str, input: &mut impl BufRead, out: &mut impl Write) -> Result<String> {
    write!(out, "{prompt}")?;
    out.flush()?;
    let mut buf = String::new();
    input.read_line(&mut buf)?;
    Ok(buf)
}

/// Copy `reader` line-by-line to `out` (so the user sees the provider CLI's
/// consent URL / instructions as they arrive) while also returning everything
/// read, `\n`-joined, for token extraction.
fn tee_lines(reader: impl BufRead, out: &mut impl Write) -> Result<String> {
    let mut captured = String::new();
    for line in reader.lines() {
        let line = line?;
        writeln!(out, "{line}")?;
        captured.push_str(&line);
        captured.push('\n');
    }
    Ok(captured)
}

/// Write the command's result — where the minted token was sealed and what to
/// do next — to `out` (stdout in production).
fn write_mint_summary(out: &mut impl Write, account: &str, vault_path: &Path) -> Result<()> {
    writeln!(
        out,
        "✓ Minted and vaulted a Claude setup-token for account '{account}' \
         (LongLivedIssuedToken, shared) at {}",
        vault_path.display()
    )?;
    writeln!(
        out,
        "  This is a fleet-wide credential; sync it to a remote server with \
         `ah credentials push --server <url>` (CM2) to use it on all executors."
    )?;
    Ok(())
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

    let captured = match child.stdout.take() {
        // Rust's stdout is line-buffered, so each teed line reaches the user
        // immediately — the consent URL must be visible while the CLI waits.
        Some(stdout) => tee_lines(BufReader::new(stdout), &mut std::io::stdout().lock())?,
        None => String::new(),
    };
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
        writeln!(
            std::io::stderr(),
            "Reading a pre-minted setup token from stdin…"
        )?;
        let mut buf = String::new();
        std::io::stdin().read_line(&mut buf)?;
        let t = buf.trim().to_string();
        if t.is_empty() {
            bail!("no token provided on stdin");
        }
        t
    } else {
        writeln!(
            std::io::stderr(),
            "Minting a long-lived Claude setup-token via `{claude_bin} setup-token`.\n\
             Complete the consent in the browser it opens (your already-authenticated\n\
             session approves it). The token will be captured and sealed in the vault."
        )?;
        let output = run_claude_setup_token(claude_bin)?;
        match extract_anthropic_token(&output) {
            Some(t) => t,
            None => {
                // The CLI's output format changed or the token wasn't on stdout;
                // fall back to an explicit paste so we never silently fail.
                let line = prompt_line(
                    "Could not auto-detect the token in the output. Paste it here: ",
                    &mut std::io::stdin().lock(),
                    &mut std::io::stderr(),
                )?;
                let t = line.trim().to_string();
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

    write_mint_summary(&mut std::io::stdout().lock(), account, &path)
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

    /// The prompt is written verbatim (no newline) and flushed before the read,
    /// and the line read back is returned untrimmed.
    #[test]
    fn prompt_line_writes_prompt_then_reads_one_line() {
        let mut input = std::io::Cursor::new(b"hunter2\r\nsecond line\n".to_vec());
        let mut out = FlushTracker::default();
        let line = prompt_line("Vault passphrase: ", &mut input, &mut out).expect("prompt");
        assert_eq!(line, "hunter2\r\n");
        assert_eq!(
            String::from_utf8(out.flushed).expect("utf8"),
            "Vault passphrase: "
        );
        assert!(
            out.pending.is_empty(),
            "prompt must be flushed before reading"
        );
    }

    #[test]
    fn prompt_line_returns_empty_on_eof() {
        let mut input = std::io::Cursor::new(Vec::new());
        let mut out = Vec::new();
        let line = prompt_line("Paste it here: ", &mut input, &mut out).expect("prompt");
        assert!(line.is_empty());
    }

    /// The tee shows every line to the user and captures the same text for
    /// token extraction; CRLF from the child is normalised by `lines()`.
    #[test]
    fn tee_lines_echoes_and_captures_child_output() {
        let child_out =
            "Open https://example.invalid/consent\r\nsk-ant-oat01-abcdEFGH1234_long-token\n";
        let mut out = Vec::new();
        let captured =
            tee_lines(std::io::Cursor::new(child_out.as_bytes()), &mut out).expect("tee");
        let expected =
            "Open https://example.invalid/consent\nsk-ant-oat01-abcdEFGH1234_long-token\n";
        assert_eq!(captured, expected);
        assert_eq!(String::from_utf8(out).expect("utf8"), expected);
        assert_eq!(
            extract_anthropic_token(&captured).as_deref(),
            Some("sk-ant-oat01-abcdEFGH1234_long-token")
        );
    }

    /// Pins the result text `ah credentials mint` prints to stdout.
    #[test]
    fn mint_summary_text() {
        let mut out = Vec::new();
        write_mint_summary(&mut out, "work", Path::new("vault-dir")).expect("summary");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "✓ Minted and vaulted a Claude setup-token for account 'work' \
             (LongLivedIssuedToken, shared) at vault-dir\n  \
             This is a fleet-wide credential; sync it to a remote server with \
             `ah credentials push --server <url>` (CM2) to use it on all executors.\n"
        );
    }

    /// A failing writer surfaces as an error instead of a `println!` panic.
    #[test]
    fn write_errors_propagate() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(write_mint_summary(&mut Broken, "work", Path::new("p")).is_err());
        assert!(tee_lines(std::io::Cursor::new(b"x\n".to_vec()), &mut Broken).is_err());
        assert!(prompt_line("p: ", &mut std::io::Cursor::new(Vec::new()), &mut Broken).is_err());
    }

    /// A writer that buffers until `flush`, so a test can tell whether the
    /// prompt was actually flushed (a buffered stderr would otherwise hide it).
    #[derive(Default)]
    struct FlushTracker {
        pending: Vec<u8>,
        flushed: Vec<u8>,
    }

    impl Write for FlushTracker {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.pending.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.flushed.append(&mut self.pending);
            Ok(())
        }
    }
}
