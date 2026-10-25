// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A scripted stand-in for the automation host's per-conversation sync
//! requests (HBR6, `specs/Chat-History-Sync-State.md` §5.7), for the
//! `ah chat-history backfill` end-to-end tests.
//!
//! **Why a stand-in.** The real host (`electron-app/src/main/automation-rpc.ts`)
//! signs in to a provider's web app with a real account, which a test can
//! neither reach nor own, and it cannot be driven into throttles, deletions,
//! reorderings or kills on demand. This stand-in speaks the host's real
//! stdio JSON-RPC (`ready`, `listConversationEnvelopes`,
//! `fetchConversations`, `shutdown`) with the wire shapes the real host
//! produces, in **one session** for a whole sweep, as the real host does. How
//! the real host produces those shapes from a provider is covered in real
//! Chromium by `electron-app/src/main/browser-automation/adapters/__tests__/chat-history-sync-listing.test.ts`.
//!
//! **How it is scripted.** The listing is mutable: the test computes every
//! page a listing can be asked for from a model of the provider's index
//! ([`chatgpt_pages`], [`grok_pages`], [`whole_page`]) and writes it as an
//! answer file keyed by `(profile, context, archived, page cursor)`; it
//! rewrites them between runs to change the provider's state, or writes the
//! pages of one run from two states to change it during a listing. Reads are
//! answered per conversation (`fetch-<id>.json`), else from a template
//! (`fetch-default.json`, `__ID__` replaced by the id). The stand-in can also
//! answer every read after the `n`-th with a throttle stop, or kill the CLI
//! (`kill -9` of its parent) when the `n`-th read arrives, before answering
//! it, or hold every answer to a profile behind a gate file until the test
//! removes it (for at most 120 s): a test can then act at a known point
//! between a sweep's request and its answer, as the HBR7 test of two
//! concurrent sweeps must. Every request is appended to `requests.log` and every start to
//! `starts.log`, so the tests assert on what the CLI sent.
//!
//! **The account.** Every result of the real host carries the session's
//! provider account id (`providerAccountId`, HBR8, spec §4.1.1, §5.7). The
//! stand-in adds it to every answer that has none, from the id the test signed
//! the profile in to ([`SyncHost::sign_in`] for every provider at once, from an
//! email, or [`SyncHost::sign_in_id`]); a profile signed in to nothing gets
//! answers without one. A replacement host (the `n`-th start) can report
//! another account ([`SyncHost::sign_in_id_from_start`]), and a host can die
//! at the `n`-th read ([`SyncHost::exit_at_fetch`]). The ids are invented and
//! have their provider's shape ([`invented_account_id`]).
//! How the real host obtains and checks the id is covered in real Chromium by
//! the Electron tests of spec §9 tests 24 and 25.
//!
//! An unscripted listing page is answered with a JSON-RPC error (`-32603`),
//! never with an empty page, so a sweep that asks for more than the test
//! expects shows it.

#![allow(dead_code)] // shared through `#[path]` by several test binaries

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

/// The stand-in host. See the module docs.
pub const SYNC_HOST_SCRIPT: &str = r#"#!/bin/sh
dir="$(cd "$(dirname "$0")" && pwd)"
printf 'start\n' >> "$dir/starts.log"
# This start's number: a test can make a replacement host report another
# account (`account-id-<provider>.<n>`).
start_no="$(wc -l < "$dir/starts.log" | tr -d ' ')"
# Print a JSON-RPC result, with the provider account id of the profile's
# session added when the scripted answer carries none, as the real host adds
# it to every result (specs/Chat-History-Sync-State.md §5.7).
reply() {
  body="$3"
  acct=""
  if [ -f "$adir/account-id-$2.$start_no" ]; then acct="$(cat "$adir/account-id-$2.$start_no")"
  elif [ -f "$adir/account-id-$2" ]; then acct="$(cat "$adir/account-id-$2")"; fi
  case "$body" in
    *'"providerAccountId"'*) ;;
    '{}') [ -z "$acct" ] || body="{\"providerAccountId\":\"$acct\"}" ;;
    *) [ -z "$acct" ] || body="{\"providerAccountId\":\"$acct\",${body#\{}" ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$body"
}
if [ -f "$dir/no-ready" ]; then sleep 3600; exit 0; fi
printf '%s\n' '{"jsonrpc":"2.0","method":"ready"}'
while IFS= read -r request; do
  case "$request" in
    *'"method":"listConversationEnvelopes"'*) kind=list ;;
    *'"method":"fetchConversations"'*) kind=fetch ;;
    *'"method":"shutdown"'*) exit 0 ;;
    *) continue ;;
  esac
  printf '%s\n' "$request" >> "$dir/requests.log"
  id="$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
  prof="$(printf '%s\n' "$request" | sed -n 's/.*"profilePath":"\([^"]*\)".*/\1/p')"
  prof="${prof##*/}"
  pname="$(printf '%s\n' "$request" | sed -n 's/.*"provider":"\([a-z]*\)".*/\1/p')"
  adir="$dir/answers/$prof"
  # A gate holds every answer of the profile until the test removes it,
  # for at most 120 s, so a test that fails before opening it cannot leave
  # the stand-in waiting.
  gate_waits=0
  while [ -f "$adir/gate" ] && [ "$gate_waits" -lt 1200 ]; do
    sleep 0.1; gate_waits=$((gate_waits + 1))
  done
  # Per-profile failures: an exit, a request never answered, or a
  # scripted JSON-RPC error object, for every request of the profile.
  if [ -f "$adir/exit" ]; then exit 0; fi
  if [ -f "$adir/hang" ]; then sleep 3600; exit 0; fi
  if [ -f "$adir/error.json" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"error":%s}\n' "$id" "$(cat "$adir/error.json")"
    continue
  fi
  if [ "$kind" = list ]; then
    ctx="$(printf '%s\n' "$request" | sed -n 's/.*"context":"\([^"]*\)".*/\1/p')"
    case "$request" in *'"archived":true'*) arc=1 ;; *) arc=0 ;; esac
    cur="$(printf '%s\n' "$request" | sed -n 's/.*"pageCursor":"\([^"]*\)".*/\1/p')"
    if [ -z "$ctx" ]; then key=first; else key="$ctx-$arc-${cur:-start}"; fi
    answer="$adir/list-$key.json"
    if [ ! -f "$answer" ]; then
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"unscripted listing page %s"}}\n' "$id" "$key"
      continue
    fi
    reply "$id" "$pname" "$(cat "$answer")"
  else
    conv="$(printf '%s\n' "$request" | sed -n 's/.*"items":\[[^]]*"id":"\([^"]*\)".*/\1/p')"
    n="$(cat "$dir/fetch-count" 2>/dev/null || echo 0)"
    n=$((n + 1))
    printf '%s\n' "$n" > "$dir/fetch-count"
    if [ -f "$dir/kill-at-fetch" ] && [ "$n" -eq "$(cat "$dir/kill-at-fetch")" ]; then
      kill -9 "$PPID"
      exit 0
    fi
    # A host that dies at the n-th read, without answering it.
    if [ -f "$dir/exit-at-fetch" ] && [ "$n" -eq "$(cat "$dir/exit-at-fetch")" ]; then
      exit 0
    fi
    if [ -f "$dir/throttle-after" ] && [ "$n" -gt "$(cat "$dir/throttle-after")" ]; then
      answer="$dir/throttle.json"
    elif [ -f "$adir/fetch-$conv.json" ]; then
      answer="$adir/fetch-$conv.json"
    else
      answer="$adir/fetch-default.json"
    fi
    if [ ! -f "$answer" ]; then
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"unscripted read %s"}}\n' "$id" "$conv"
      continue
    fi
    reply "$id" "$pname" "$(sed "s/__ID__/$conv/g" "$answer")"
  fi
done
"#;

/// A [`SYNC_HOST_SCRIPT`] in its own directory.
pub struct SyncHost {
    pub dir: PathBuf,
    pub path: PathBuf,
}

impl SyncHost {
    pub fn new(root: &Path) -> Self {
        let dir = root.join("sync-host");
        std::fs::create_dir_all(dir.join("answers")).expect("mkdir host answers");
        let path = dir.join("host");
        std::fs::write(&path, SYNC_HOST_SCRIPT).expect("write the stand-in host");
        let mut perms = std::fs::metadata(&path).expect("host metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod the stand-in host");
        Self { dir, path }
    }

    fn profile_dir(&self, profile: &str) -> PathBuf {
        let dir = self.dir.join("answers").join(profile);
        std::fs::create_dir_all(&dir).expect("mkdir profile answers");
        dir
    }

    /// Remove every listing answer of `profile` (the read answers stay).
    pub fn clear_listing(&self, profile: &str) {
        let dir = self.profile_dir(profile);
        for entry in std::fs::read_dir(&dir).expect("read answers") {
            let path = entry.expect("answer entry").path();
            if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("list-")) {
                std::fs::remove_file(path).expect("remove a listing answer");
            }
        }
    }

    /// Answer the listing request named by `key` (`first`, or
    /// `<context>-<0|1>-<cursor|start>`).
    pub fn answer_list(&self, profile: &str, key: &str, page: &Value) {
        std::fs::write(
            self.profile_dir(profile).join(format!("list-{key}.json")),
            page.to_string(),
        )
        .expect("write a listing answer");
    }

    /// Answer the listing request named by `key` with a JSON-RPC error.
    pub fn fail_list(&self, profile: &str, key: &str) {
        let _ = std::fs::remove_file(self.profile_dir(profile).join(format!("list-{key}.json")));
    }

    /// Answer every request of `profile` with the JSON-RPC error `error`
    /// (`{"code", "message", "data"?}`), as the real host does for a
    /// signed-out page (`-32003`) or a browser that cannot start (`-32006`).
    pub fn fail_profile(&self, profile: &str, error: &Value) {
        std::fs::write(
            self.profile_dir(profile).join("error.json"),
            error.to_string(),
        )
        .expect("write an error answer");
    }

    /// Never answer a request of `profile` (a hung host).
    pub fn hang_profile(&self, profile: &str) {
        std::fs::write(self.profile_dir(profile).join("hang"), "").expect("write the hang hook");
    }

    /// Exit when a request of `profile` arrives (a host that died).
    pub fn exit_on_profile(&self, profile: &str) {
        std::fs::write(self.profile_dir(profile).join("exit"), "").expect("write the exit hook");
    }

    /// Start without ever reporting ready (`true`), or as usual (`false`).
    pub fn never_ready(&self, on: bool) {
        let path = self.dir.join("no-ready");
        if on {
            std::fs::write(path, "").expect("write the no-ready hook");
        } else {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Hold every answer to `profile` (the request is still logged) until
    /// [`Self::open_gate`]: lets a test act between two sweeps' requests.
    pub fn close_gate(&self, profile: &str) {
        std::fs::write(self.profile_dir(profile).join("gate"), "").expect("write the gate");
    }

    pub fn open_gate(&self, profile: &str) {
        let _ = std::fs::remove_file(self.profile_dir(profile).join("gate"));
    }

    /// Remove the failure hooks of `profile`.
    pub fn heal_profile(&self, profile: &str) {
        for name in ["error.json", "hang", "exit"] {
            let _ = std::fs::remove_file(self.profile_dir(profile).join(name));
        }
    }

    /// Answer reads of `id` with `result`.
    pub fn answer_fetch(&self, profile: &str, id: &str, result: &Value) {
        std::fs::write(
            self.profile_dir(profile).join(format!("fetch-{id}.json")),
            result.to_string(),
        )
        .expect("write a read answer");
    }

    pub fn clear_fetch(&self, profile: &str, id: &str) {
        let _ = std::fs::remove_file(self.profile_dir(profile).join(format!("fetch-{id}.json")));
    }

    /// Answer every other read with `template` (`__ID__` is the id).
    pub fn answer_fetch_default(&self, profile: &str, template: &Value) {
        std::fs::write(
            self.profile_dir(profile).join("fetch-default.json"),
            template.to_string(),
        )
        .expect("write the read template");
    }

    /// Answer every read after the `n`-th of the next run with a throttle stop.
    pub fn throttle_after(&self, n: usize, retry_after_secs: u64) {
        std::fs::write(self.dir.join("throttle-after"), format!("{n}\n")).expect("write");
        std::fs::write(
            self.dir.join("throttle.json"),
            json!({
                "threads": [], "empty": [], "failures": [], "deferred": ["__ID__"],
                "throttleStop": { "status": 429, "retryAfterSecs": retry_after_secs },
            })
            .to_string(),
        )
        .expect("write the throttle answer");
    }

    /// Kill the CLI when the `n`-th read of the next run arrives.
    pub fn kill_at_fetch(&self, n: usize) {
        std::fs::write(self.dir.join("kill-at-fetch"), format!("{n}\n")).expect("write");
    }

    /// Exit, without answering, when the `n`-th read of the next run arrives
    /// (a host that died; the CLI starts a new one and sends the read again).
    pub fn exit_at_fetch(&self, n: usize) {
        std::fs::write(self.dir.join("exit-at-fetch"), format!("{n}\n")).expect("write");
    }

    /// Sign `profile` in to the account of `email` at every provider: each
    /// answer for the profile carries [`invented_account_id`] of the
    /// provider and the email.
    pub fn sign_in(&self, profile: &str, email: &str) {
        for provider in ["chatgpt", "claude", "gemini", "grok"] {
            self.sign_in_id(profile, provider, &invented_account_id(provider, email));
        }
    }

    /// Sign `profile` in to the account `id` of `provider`.
    pub fn sign_in_id(&self, profile: &str, provider: &str, id: &str) {
        std::fs::write(
            self.profile_dir(profile).join(format!("account-id-{provider}")),
            id,
        )
        .expect("write the account id");
    }

    /// Make the `start`-th start of the host (a replacement host) report the
    /// account `id` of `provider` for `profile`.
    pub fn sign_in_id_from_start(&self, profile: &str, provider: &str, start: usize, id: &str) {
        std::fs::write(
            self.profile_dir(profile).join(format!("account-id-{provider}.{start}")),
            id,
        )
        .expect("write the replacement host's account id");
    }

    /// Answer `profile`'s requests with no account id (the stand-in's
    /// default for a profile never signed in).
    pub fn sign_out_ids(&self, profile: &str) {
        let dir = self.profile_dir(profile);
        for entry in std::fs::read_dir(&dir).expect("read answers") {
            let path = entry.expect("answer entry").path();
            if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("account-id-")) {
                std::fs::remove_file(path).expect("remove an account id");
            }
        }
    }

    /// Forget the request log, the read counter, and the throttle and kill hooks.
    pub fn new_run(&self) {
        for name in [
            "requests.log",
            "fetch-count",
            "throttle-after",
            "kill-at-fetch",
            "exit-at-fetch",
        ] {
            let _ = std::fs::remove_file(self.dir.join(name));
        }
    }

    /// Every request since [`Self::new_run`], as `(method, params)`.
    pub fn requests(&self) -> Vec<(String, Value)> {
        std::fs::read_to_string(self.dir.join("requests.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let request: Value = serde_json::from_str(line).expect("request is JSON");
                (
                    request["method"].as_str().unwrap_or_default().to_string(),
                    request["params"].clone(),
                )
            })
            .collect()
    }

    /// The listing requests since [`Self::new_run`].
    pub fn list_requests(&self) -> Vec<Value> {
        self.requests()
            .into_iter()
            .filter(|(m, _)| m == "listConversationEnvelopes")
            .map(|(_, p)| p)
            .collect()
    }

    /// The ids read since [`Self::new_run`], in order.
    pub fn fetched_ids(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|(m, _)| m == "fetchConversations")
            .flat_map(|(_, p)| {
                p["items"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|i| i["id"].as_str().map(String::from))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .collect()
    }

    /// How often the host was started.
    pub fn starts(&self) -> usize {
        std::fs::read_to_string(self.dir.join("starts.log"))
            .unwrap_or_default()
            .lines()
            .count()
    }
}

/// An invented provider account id of `provider`'s shape
/// (`specs/Chat-History-Sync-State.md` §4.1.2), derived from `seed` (an
/// invented email), so one seed is one account at every provider and two
/// seeds are two accounts: ChatGPT `user-` and 24 letters or digits, Claude
/// and Grok a lowercase UUID, Gemini 21 digits.
pub fn invented_account_id(provider: &str, seed: &str) -> String {
    // FNV-1a over the seed, twice with different offsets: 32 hex digits.
    let fnv = |offset: u64| {
        seed.bytes().fold(offset, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
    };
    let hex = format!(
        "{:016x}{:016x}",
        fnv(0xcbf2_9ce4_8422_2325),
        fnv(0x8422_2325_cbf2_9ce4)
    );
    match provider {
        "chatgpt" => format!("user-{}", &hex[..24]),
        "gemini" => hex.bytes().take(21).map(|b| char::from(b'0' + b % 10)).collect(),
        _ => format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        ),
    }
}

/// The account key of [`invented_account_id`] (spec §4.1: `id:<id>`).
pub fn invented_account_key(provider: &str, seed: &str) -> String {
    format!("id:{}", invented_account_id(provider, seed))
}

/// One conversation of a provider's index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conv {
    pub id: String,
    pub updated: DateTime<Utc>,
    pub archived: bool,
    /// The account context that lists it.
    pub context: String,
}

impl Conv {
    pub fn new(id: &str, updated: DateTime<Utc>) -> Self {
        Self {
            id: id.to_string(),
            updated,
            archived: false,
            context: "default".to_string(),
        }
    }

    pub fn item(&self) -> Value {
        json!({
            "id": self.id,
            "title": format!("Invented {}", self.id),
            "createdAt": iso(self.updated - chrono::Duration::days(1)),
            "updatedAt": iso(self.updated),
            "archived": self.archived,
            "accountContext": self.context,
        })
    }
}

/// `n` conversations `<prefix>-0001`… updated `spacing_minutes` apart, the
/// newest (`-0001`) at `newest`.
pub fn convs(prefix: &str, n: usize, newest: DateTime<Utc>, spacing_minutes: i64) -> Vec<Conv> {
    (0..n)
        .map(|i| {
            Conv::new(
                &format!("{prefix}-{:04}", i + 1),
                newest - chrono::Duration::minutes(spacing_minutes * i as i64),
            )
        })
        .collect()
}

pub fn iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// The provider's order: newest update first (equal times by id).
pub fn sorted(convs: &[Conv]) -> Vec<Conv> {
    let mut out = convs.to_vec();
    out.sort_by(|a, b| b.updated.cmp(&a.updated).then(a.id.cmp(&b.id)));
    out
}

/// Every page of one ChatGPT listing as the real host answers it: offset
/// paging with the one-item overlap (`next = max(offset + len − 1,
/// offset + 1)`), `end` at `total` or an empty page. `items` are already in
/// listing order. Returns `(cursor key, page)` pairs; the first is `start`.
pub fn chatgpt_pages(items: &[Conv], page_size: usize) -> Vec<(String, Value)> {
    let total = items.len();
    let mut pages = Vec::new();
    let mut offset = 0usize;
    loop {
        let page: Vec<Value> = items.iter().skip(offset).take(page_size).map(Conv::item).collect();
        let len = page.len();
        let end = len == 0 || offset + len >= total || (offset > 0 && len <= 1);
        let next = (offset + len).saturating_sub(1).max(offset + 1);
        let key = if offset == 0 {
            "start".to_string()
        } else {
            offset.to_string()
        };
        let mut answer = json!({
            "items": page,
            "end": end,
            "total": total,
            "listingSource": "api",
        });
        if !end {
            answer["nextPageCursor"] = json!(next.to_string());
        }
        pages.push((key, answer));
        if end {
            break;
        }
        offset = next;
    }
    pages
}

/// Every page of one Grok listing: token paging (`t1`, `t2`, …), `end` at a
/// page without a next token.
pub fn grok_pages(items: &[Conv], page_size: usize) -> Vec<(String, Value)> {
    let chunks: Vec<&[Conv]> = if items.is_empty() {
        vec![&[]]
    } else {
        items.chunks(page_size).collect()
    };
    chunks
        .iter()
        .enumerate()
        .map(|(i, chunk)| {
            let key = if i == 0 {
                "start".to_string()
            } else {
                format!("t{i}")
            };
            let end = i + 1 == chunks.len();
            let mut answer = json!({
                "items": chunk.iter().map(Conv::item).collect::<Vec<_>>(),
                "end": end,
                "listingSource": "api",
            });
            if !end {
                answer["nextPageCursor"] = json!(format!("t{}", i + 1));
            }
            (key, answer)
        })
        .collect()
}

/// Claude and Gemini: one page holding every conversation.
pub fn whole_page(items: &[Conv]) -> Value {
    json!({
        "items": items.iter().map(Conv::item).collect::<Vec<_>>(),
        "end": true,
        "total": items.len(),
        "listingSource": "api",
    })
}

/// Write a paged listing of `context` (`archived` or not), and, for the
/// sweep's first listing, the `first` answer with the account and contexts.
pub fn install_listing(
    host: &SyncHost,
    profile: &str,
    context: &str,
    archived: bool,
    pages: &[(String, Value)],
    first: Option<(&str, &[&str])>,
) {
    let a = u8::from(archived);
    for (cursor, page) in pages {
        host.answer_list(profile, &format!("{context}-{a}-{cursor}"), page);
    }
    if let Some((email, contexts)) = first {
        let mut page = pages[0].1.clone();
        page["accountEmail"] = json!(email);
        page["contexts"] = json!(contexts);
        host.answer_list(profile, "first", &page);
        host.sign_in(profile, email);
    }
}

/// A read answer: one thread with two turns, captured (with a source) or
/// page-scraped.
pub fn thread_answer(provider: &str, id: &str, answer: &str, captured: bool) -> Value {
    let mut thread = json!({
        "id": id,
        "title": format!("Invented {id}"),
        "turns": [
            { "role": "user", "content": format!("question about {id}") },
            { "role": "assistant", "content": answer },
        ],
    });
    if captured {
        thread["source"] = json!({
            "provider": provider,
            "schema": format!("{provider}.invented-capture/v1"),
            "capturedAt": "2026-10-20T08:00:00Z",
            "body": format!("{{\"id\":\"{id}\",\"answer\":\"{answer}\"}}"),
        });
    }
    json!({ "threads": [thread], "empty": [], "failures": [], "deferred": [] })
}

/// A read that found no turns.
pub fn empty_answer(id: &str) -> Value {
    json!({ "threads": [], "empty": [{ "id": id }], "failures": [], "deferred": [] })
}

/// A failed read.
pub fn failure_answer(id: &str, status: u16, kind: &str) -> Value {
    json!({
        "threads": [], "empty": [],
        "failures": [{ "id": id, "status": status, "kind": kind, "error": format!("HTTP {status}") }],
        "deferred": [],
    })
}
