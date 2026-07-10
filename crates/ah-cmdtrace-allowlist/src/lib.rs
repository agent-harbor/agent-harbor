// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//! Shared per-command allowlist for proxy-driven command routing.
//!
//! This crate owns the single source of truth for the SSH-Remote-Sessions
//! per-command allowlist that decides which of an agent's many `exec` calls are
//! rewrite-routed to the remote command-exec service. It is linked by BOTH:
//!
//! * the command-trace shim (`ah-command-trace-shim`), which is the READER /
//!   MATCHER: at each exec decision it renders the intercepted command and asks
//!   whether it matches an allowlist entry; and
//! * the ACP client (`ah-agents`), which is a WRITER: it learns each declared
//!   tool command from the agent's `session/update` / `request_permission`
//!   frames and inserts it before responding.
//!
//! Because both sides link the same module, the write format and the match
//! logic can never drift. See
//! `specs/Public/Proxy-Driven-Command-Routing.md` (§Design → "Shared module:
//! cmdtrace-allowlist").
//!
//! The crate is intentionally dependency-free (plain `std`): the shim is an
//! `LD_PRELOAD`'d `cdylib` with strict dependency constraints, so nothing heavy
//! (tokio, serde_json, …) may leak into it through here.
//!
//! # Transport (M20)
//!
//! The authoritative allowlist lives in the command-trace service (server-owned).
//! Writers — the ACP client and the LLM API proxy — [`insert`](Allowlist::insert)
//! declared tool commands; the shim consumes matches per exec via the service's
//! atomic match-and-consume RPC ([`take_match`](Allowlist::take_match)). The
//! legacy newline-separated file transport (`AH_CMDTRACE_ALLOWLIST_FILE`) was
//! retired; the socket service is the sole transport. Route-everything (allowlist
//! mode OFF) is the caller's decision when no service is configured — this crate
//! only speaks for the entries it holds.

use std::path::PathBuf;
use std::time::Instant;

/// A single allowlist entry: the canonical command signature plus optional
/// disambiguators.
///
/// For step 1 only [`command`](AllowlistEntry::command) is load-bearing — it is
/// the signature matched against an intercepted exec and the key for insert
/// idempotency. The optional fields are present (populated by later steps: the
/// proxy carries a `tool_use_id`, GC uses `expires_at`) but unused by the
/// current matcher / insert.
#[derive(Debug, Clone)]
pub struct AllowlistEntry {
    /// The declared shell command (as learned from the agent's tool call). This
    /// is the signature: the matcher normalizes it and looks for it inside the
    /// rendered exec, and inserts dedup on exact equality of this string.
    pub command: String,
    /// The working directory the command was declared for (unused by the step-1
    /// matcher; reserved for later disambiguation / GC).
    pub cwd: Option<PathBuf>,
    /// The proxy/ACP `tool_use` correlation id (unused by the step-1 matcher;
    /// reserved for the proxy-sourced population step).
    pub tool_use_id: Option<String>,
    /// A bounded lifetime for GC of unmatched entries (unused in step 1; the
    /// current file transport has no consume/GC).
    pub expires_at: Option<Instant>,
}

impl AllowlistEntry {
    /// Build an entry from a declared command signature, leaving the optional
    /// disambiguators empty (the common case for both the file transport and
    /// the ACP frame source in step 1).
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            cwd: None,
            tool_use_id: None,
            expires_at: None,
        }
    }

    /// The canonical signature used for matching and insert idempotency.
    pub fn signature(&self) -> &str {
        &self.command
    }
}

/// An in-memory set of allowlist entries with idempotent insert and the shared
/// matcher.
///
/// The authoritative set lives in the command-trace service (the ACP client and
/// the LLM API proxy insert declared tool commands; the shim consumes matches via
/// RPC). Both writers and the reader link this crate, so the insert/match logic
/// cannot drift.
#[derive(Debug, Clone, Default)]
pub struct Allowlist {
    entries: Vec<AllowlistEntry>,
}

impl Allowlist {
    /// An empty allowlist.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert `entry`, idempotent by signature (the exact `command` string).
    /// Returns `true` when the entry was newly added, `false` when an entry with
    /// the same signature was already present. Mirrors the ACP client's
    /// historical "skip if this exact command line is already present" dedup.
    pub fn insert(&mut self, entry: AllowlistEntry) -> bool {
        if self.entries.iter().any(|e| e.command == entry.command) {
            return false;
        }
        self.entries.push(entry);
        true
    }

    /// Whether an entry with the given exact signature is present.
    pub fn contains_signature(&self, signature: &str) -> bool {
        self.entries.iter().any(|e| e.command == signature)
    }

    /// The current entries.
    pub fn entries(&self) -> &[AllowlistEntry] {
        &self.entries
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the allowlist is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether `cmd_string` (the command rendered from an intercepted exec,
    /// after the shim's real-exec-target normalization) matches any entry and is
    /// therefore permitted to rewrite-route to the remote.
    ///
    /// This is the matching algorithm moved verbatim from the command-trace
    /// shim's `PassthroughConfig::command_is_allowed`: a command matches IFF its
    /// quote/space-normalized form contains an entry's normalized form as a
    /// substring. An empty allowlist matches nothing (fail-safe: internal
    /// helpers stay local). The caller owns the "allowlist mode OFF ⇒ route
    /// everything" decision (when the `AH_CMDTRACE_ALLOWLIST_SOCKET` env is unset);
    /// this method only speaks for the entries it holds.
    ///
    /// Normalization strips shell quoting (`'`, `"`, backslash) and all ASCII
    /// whitespace. This is load-bearing: a self-exec agent does NOT run its
    /// declared tool command verbatim — claude Code wraps it as
    /// `bash -c 'source <snapshot>; … && eval '<cmd-with-'"'"'-escaped-quotes>''`,
    /// so the raw entry (with plain single quotes) is NOT a literal substring of
    /// the exec'd argv (whose quotes are rewritten to `'"'"'`). Both sides lose
    /// their quote/space noise under normalization, so the declared command's
    /// distinctive body matches while an unrelated helper (`node`, `git`, the
    /// snapshot-writer bash) never contains the tool command and stays local.
    pub fn command_is_allowed(&self, cmd_string: &str) -> bool {
        self.position_of_match(cmd_string).is_some()
    }

    /// Match `cmd_string` (the rendered exec command) against the entries and, on
    /// the first hit, **remove that entry** and return `true` (consume-on-match).
    /// On a miss (including an empty allowlist) the set is left untouched and
    /// `false` is returned.
    ///
    /// This is the server-side atomic *match-and-consume*: the authoritative
    /// allowlist lives in the local command-trace service, and the shim asks it,
    /// per exec, whether the rendered command should rewrite-route to the remote.
    /// Consuming on a hit means a declared tool command routes **exactly once** —
    /// a later re-exec of the same signature (or a re-probe from a wrapper) no
    /// longer matches and falls back to running local, which is the fail-safe
    /// direction. Non-matching helper execs never consume anything, so a session
    /// with many helpers plus N tool calls performs N inserts and N consumes.
    ///
    /// See `specs/Public/Proxy-Driven-Command-Routing.md` (§Transport:
    /// server-owned allowlist with atomic match-and-consume).
    pub fn take_match(&mut self, cmd_string: &str) -> bool {
        match self.position_of_match(cmd_string) {
            Some(idx) => {
                self.entries.remove(idx);
                true
            }
            None => false,
        }
    }

    /// Index of the first entry whose normalized signature is a substring of the
    /// normalized `cmd_string`. Shared by [`command_is_allowed`](Self::command_is_allowed)
    /// (non-consuming predicate) and [`take_match`](Self::take_match)
    /// (consume-on-match), so both use exactly the same matching algorithm.
    fn position_of_match(&self, cmd_string: &str) -> Option<usize> {
        let hay = normalize_for_match(cmd_string);
        self.entries.iter().position(|e| {
            let needle = normalize_for_match(&e.command);
            !needle.is_empty() && hay.contains(&needle)
        })
    }
}

impl FromIterator<AllowlistEntry> for Allowlist {
    fn from_iter<I: IntoIterator<Item = AllowlistEntry>>(iter: I) -> Self {
        let mut list = Self::new();
        for entry in iter {
            list.insert(entry);
        }
        list
    }
}

/// Render a command (program + args, as raw byte vectors) into the single
/// canonical shell-command string used BOTH as the allowlist match key and as
/// the `--cmd` telemetry payload of the rewritten `ah agent record
/// --passthrough` invocation.
///
/// This is the SHARED renderer for the two interception mechanisms so their
/// rendered form can never drift:
///
/// * the `LD_PRELOAD` command-trace shim
///   (`ah-command-trace-shim`), which renders the intercepted `execve` argv
///   here before its allowlist RPC + Route rewrite; and
/// * the SBI-M4 external ptrace execve-supervisor (`ah agent static-supervise`),
///   which renders a caught static agent's `execve` argv identically before the
///   same allowlist RPC + the same mirrored Route argv.
///
/// Each argument is shell-escaped (single-quoted unless it is composed solely of
/// the "safe" set `[A-Za-z0-9_\-./]`, with embedded single quotes rendered as
/// `'\''`) and the results are space-joined. An empty arg list renders the
/// sentinel `<unknown>`.
#[must_use]
pub fn render_cmd_string(args: &[Vec<u8>]) -> String {
    if args.is_empty() {
        return "<unknown>".to_string();
    }
    args.iter().map(|a| shell_escape_bytes(a)).collect::<Vec<String>>().join(" ")
}

/// Shell-escape one argument (byte slice) for [`render_cmd_string`]. Bytes are
/// interpreted lossily as UTF-8; the "safe" character set is left bare, anything
/// else is wrapped in single quotes with `'` rendered as `'\''`.
fn shell_escape_bytes(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    if s.is_empty() {
        "''".to_string()
    } else if s
        .bytes()
        .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' | b'/'))
    {
        s.into_owned()
    } else {
        let mut escaped = String::with_capacity(s.len() + 2);
        escaped.push('\'');
        for ch in s.chars() {
            if ch == '\'' {
                escaped.push_str("'\\''");
            } else {
                escaped.push(ch);
            }
        }
        escaped.push('\'');
        escaped
    }
}

/// Normalize a command string for allowlist matching by dropping shell quoting
/// (`'`, `"`, backslash) and all ASCII whitespace. See
/// [`Allowlist::command_is_allowed`] for why this is required: the agent
/// re-quotes its declared tool command before exec'ing it (e.g. claude's
/// `eval '<cmd-with-'"'"'-escaped-quotes>'`), so a verbatim substring match
/// would fail. After normalization the declared command's distinctive body is a
/// stable substring of the wrapped exec on both sides.
///
/// Moved verbatim from the command-trace shim.
fn normalize_for_match(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '\'' && *c != '"' && *c != '\\')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `normalize_for_match` drops shell quoting and whitespace so a re-quoted
    /// command matches its declared form.
    #[test]
    fn normalize_strips_quotes_and_whitespace() {
        assert_eq!(normalize_for_match("printf 'a b' \"c\""), "printfabc");
        // The `'"'"'`-escaped single quote collapses to nothing, same as a plain
        // single quote — so an eval-re-quoted command normalizes identically.
        assert_eq!(normalize_for_match("x'\"'\"'y"), "xy");
        assert_eq!(normalize_for_match("a\\nb\tc"), "anbc");
    }

    /// An empty allowlist routes nothing (fail-safe: helpers stay local).
    #[test]
    fn empty_allowlist_routes_nothing() {
        let list = Allowlist::new();
        assert!(!list.command_is_allowed("/usr/bin/node index.js"));
        assert!(!list.command_is_allowed("git config --get remote.origin.url"));
        assert!(!list.command_is_allowed(""));
    }

    /// The declared tool command matches even when the agent re-wraps it in a
    /// snapshot-sourcing `bash -c '… && eval '<'"'"'-escaped cmd>''` — the exact
    /// shape claude-agent-acp 0.52 exec's. An unrelated helper does NOT match.
    #[test]
    fn matches_claude_eval_wrapped_command() {
        let declared = "printf 'edit+command marker %s\\n' \"$AH_REMOTE_EXEC_NONCE\" > \
                        'm12_marker.txt'; printf 'READBACK '; cat 'm12_marker.txt'; printf 'DONE\\n'";
        let mut list = Allowlist::new();
        list.insert(AllowlistEntry::new(declared));

        // Reproduce claude's wrapping: each `'` in the declared command becomes
        // `'"'"'` inside the outer `eval '…'`.
        let escaped = declared.replace('\'', "'\"'\"'");
        let wrapped = format!(
            "/bin/bash -c source /home/u/.claude/shell-snapshots/snap.sh 2>/dev/null || true \
             && shopt -u extglob 2>/dev/null || true && eval '{escaped}' < /dev/null \
             && pwd -P >| /tmp/claude-x-cwd"
        );
        assert!(
            list.command_is_allowed(&wrapped),
            "declared tool command must match its eval-wrapped exec form"
        );

        // Internal helpers the agent also runs must NOT match.
        assert!(!list.command_is_allowed("/usr/bin/node /path/to/index.js"));
        assert!(!list.command_is_allowed("git config --get remote.origin.url"));
        assert!(!list.command_is_allowed("/bin/sh -c npm root -g"));
        // The snapshot-writer bash (a different bash -c) must NOT match.
        assert!(!list.command_is_allowed(
            "/bin/bash -c -l SNAPSHOT_FILE=/x/snap.sh; echo '# Snapshot file' >| \"$SNAPSHOT_FILE\""
        ));
    }

    /// An entry whose signature normalizes to empty never matches (guards the
    /// `!needle.is_empty()` clause: an all-quote/whitespace entry must not turn
    /// into a universal match).
    #[test]
    fn empty_signature_entry_never_matches() {
        let list = Allowlist::from_iter([AllowlistEntry::new("  '' \" \"  ")]);
        assert!(!list.command_is_allowed("anything at all"));
    }

    /// `insert` is idempotent by signature: a second insert of the same command
    /// is a no-op and reports `false`; a distinct command is added.
    #[test]
    fn insert_is_idempotent_by_signature() {
        let mut list = Allowlist::new();
        assert!(list.insert(AllowlistEntry::new("printf remote-only")));
        assert!(
            !list.insert(AllowlistEntry::new("printf remote-only")),
            "re-inserting the same signature must be a no-op"
        );
        assert_eq!(list.len(), 1);

        assert!(list.insert(AllowlistEntry::new("git status")));
        assert_eq!(list.len(), 2);
        assert!(list.contains_signature("printf remote-only"));
        assert!(list.contains_signature("git status"));
    }

    /// Insert idempotency ignores the optional disambiguators — the signature is
    /// the `command` string alone (matching the file transport's line-equality
    /// dedup).
    #[test]
    fn insert_idempotency_keys_on_command_only() {
        let mut list = Allowlist::new();
        let mut a = AllowlistEntry::new("npm test");
        a.tool_use_id = Some("call_1".into());
        let mut b = AllowlistEntry::new("npm test");
        b.tool_use_id = Some("call_2".into());
        assert!(list.insert(a));
        assert!(
            !list.insert(b),
            "same command signature dedups regardless of tool_use_id"
        );
        assert_eq!(list.len(), 1);
    }

    /// `take_match` consumes on a hit: the matched entry is removed and a second
    /// match of the same command returns `false` (proves consumption). A miss
    /// leaves the set untouched, and an empty allowlist never matches.
    #[test]
    fn take_match_consumes_on_hit() {
        let mut list = Allowlist::from_iter([
            AllowlistEntry::new("printf remote-only"),
            AllowlistEntry::new("git status"),
        ]);

        // Miss: nothing consumed.
        assert!(!list.take_match("/usr/bin/node index.js"));
        assert_eq!(list.len(), 2);

        // Hit: the matching entry is removed.
        assert!(list.take_match("printf remote-only < /dev/null"));
        assert_eq!(list.len(), 1);
        assert!(!list.contains_signature("printf remote-only"));
        assert!(list.contains_signature("git status"));

        // Second match of the same (now-consumed) command returns false.
        assert!(!list.take_match("printf remote-only < /dev/null"));
        assert_eq!(list.len(), 1);

        // The other entry still matches and is consumed exactly once.
        assert!(list.take_match("git status --porcelain"));
        assert!(list.is_empty());
        assert!(!list.take_match("git status --porcelain"));
    }

    /// `take_match` on an empty allowlist returns `false` (fail-safe: helpers
    /// stay local) and does not panic.
    #[test]
    fn take_match_on_empty_returns_false() {
        let mut list = Allowlist::new();
        assert!(!list.take_match("anything at all"));
        assert!(!list.take_match(""));
        assert!(list.is_empty());
    }
}
