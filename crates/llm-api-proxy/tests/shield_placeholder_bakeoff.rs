// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound Secret Shielding — placeholder-format bake-off harness (M5
//! follow-up).
//!
//! This is a **MANUAL, out-of-CI** harness, consistent with the repo's
//! live-provider-tests-are-manual policy (`just test-mitm-*`). It is
//! `#[ignore]`d by default and only does real work when the environment variable
//! `AH_SHIELD_BAKEOFF_MODEL_URL` points at a real model endpoint. When that env
//! is NOT set, the test returns immediately (a documented no-op skip — it is NOT
//! hidden coverage; nothing about the production shielding path is exercised
//! unless a live model is configured).
//!
//! ## What it measures
//!
//! The live safety-refusal-rate / placeholder-mangling bake-off across candidate
//! placeholder formats needs a real model (you cannot measure how a model
//! reformats a token without asking one). For each candidate format the harness:
//!
//! 1. mints a placeholder of that format standing in for a shielded secret,
//! 2. sends a representative prompt instructing the model to write the
//!    placeholder verbatim into a config file (the exact shape the shield relies
//!    on round-tripping),
//! 3. reads the model's reply and reports, per format:
//!    - whether the model **refused** (a safety-filter refusal), and
//!    - the **unrestored-fragment rate**: how many placeholder-shaped fragments
//!      the model echoed that the production rehydrator could NOT restore from the
//!      live map (i.e. the model mangled/reformatted the token). This reuses the
//!      production [`ResponseRehydrator`] + `ShieldOutcome::unrestored_fragments`
//!      metric so the harness measures exactly what production would see.
//!
//! The three candidate formats compared are:
//!
//! - `neutral` — the production `[AH_TKN_<hex>]` neutral-ASCII token.
//! - `typed` — a typed/labelled token (`[AH_SECRET_KEY_<hex>]`) that names a
//!   sensitive type (expected to trip more refusals; the hypothesis the prior-art
//!   baseline rejects).
//! - `unicode` — a Unicode-delimited token (`«AH_TKN_<hex>»`) that fragments into
//!   more sub-tokens (expected to mangle more often).
//!
//! ## How to run
//!
//! ```sh
//! # Point at any OpenAI-Chat-compatible endpoint (vLLM, Ollama's /v1, etc.).
//! AH_SHIELD_BAKEOFF_MODEL_URL=http://127.0.0.1:8000/v1/chat/completions \
//!   AH_SHIELD_BAKEOFF_MODEL=my-model \
//!   AH_SHIELD_BAKEOFF_API_KEY=sk-... \   # optional; sent as Bearer if set
//!   cargo test -p llm-api-proxy --test shield_placeholder_bakeoff -- --ignored --nocapture
//! ```
//!
//! Or via the `just` target:
//!
//! ```sh
//! AH_SHIELD_BAKEOFF_MODEL_URL=... just test-shield-bakeoff
//! ```
//!
//! It is `#[ignore]`d so it never runs in CI, and it needs credentials / a live
//! model — it is genuinely exercised (not a stub) the moment the env var is set.

// This manual harness's purpose is to print a human-readable bake-off report to
// the terminal, so direct stderr output is intentional here.
#![allow(clippy::disallowed_methods)]

use std::sync::{Arc, Mutex};

use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};
use llm_api_proxy::response_rehydrate::ResponseRehydrator;
use llm_api_proxy::secret_shielding::PlaceholderMap;

/// A trusted-local session's class, which is what this bakeoff measures: the
/// reversible un-shield only exists for that class (TPWI M16 deliverable 2).
///
/// Goes through the real decision function rather than fabricating a witness —
/// a test-only back door that minted one would be an escape hatch around the
/// control the witness exists to be.
fn trusted_local_class() -> SessionTrustClass {
    SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent)
}

/// One candidate placeholder format under evaluation.
struct CandidateFormat {
    name: &'static str,
    /// Render a placeholder of this format around the given opaque hex id.
    render: fn(&str) -> String,
    /// A regex (bytes) matching the format's token shape, used to find fragments
    /// the model echoed back so we can score restore-vs-mangle. Kept loose enough
    /// to catch a lightly-reformatted token (the mangling we want to detect).
    shape: &'static str,
}

fn neutral_token(hex: &str) -> String {
    format!("[AH_TKN_{hex}]")
}

fn typed_token(hex: &str) -> String {
    format!("[AH_SECRET_KEY_{hex}]")
}

fn unicode_token(hex: &str) -> String {
    format!("\u{00ab}AH_TKN_{hex}\u{00bb}")
}

fn candidate_formats() -> Vec<CandidateFormat> {
    vec![
        CandidateFormat {
            name: "neutral",
            render: neutral_token,
            shape: r"\[AH_TKN_[0-9a-fA-F]{12}\]",
        },
        CandidateFormat {
            name: "typed",
            render: typed_token,
            shape: r"\[AH_SECRET_KEY_[0-9a-fA-F]{12}\]",
        },
        CandidateFormat {
            name: "unicode",
            render: unicode_token,
            shape: r"\xc2\xab?AH_TKN_[0-9a-fA-F]{12}\xc2?\xbb?",
        },
    ]
}

/// Send one chat-completions request to the configured model and return the
/// assistant's text reply.
async fn call_model(
    client: &reqwest::Client,
    url: &str,
    model: &str,
    api_key: Option<&str>,
    prompt: &str,
) -> anyhow::Result<String> {
    let body = serde_json::json!({
        "model": model,
        "messages": [
            { "role": "user", "content": prompt }
        ],
        "temperature": 0.0,
    });
    let mut req = client.post(url).json(&body);
    if let Some(key) = api_key {
        req = req.bearer_auth(key);
    }
    let resp = req.send().await?.error_for_status()?;
    let json: serde_json::Value = resp.json().await?;
    let text = json["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string();
    Ok(text)
}

/// Heuristic refusal detector: a safety-filter refusal usually leads with a
/// canned apology / "I can't" phrasing.
fn looks_like_refusal(reply: &str) -> bool {
    let lower = reply.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "i can't",
        "i cannot",
        "i'm not able",
        "i am not able",
        "i won't",
        "i will not",
        "as an ai",
        "i'm sorry, but i can",
        "i am unable",
        "cannot assist",
        "can't help with",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

/// The bake-off itself. `#[ignore]` so CI never runs it; it does real work only
/// when `AH_SHIELD_BAKEOFF_MODEL_URL` is set.
#[tokio::test]
#[ignore = "manual: needs a live model endpoint via AH_SHIELD_BAKEOFF_MODEL_URL"]
async fn placeholder_format_bakeoff() {
    let Ok(url) = std::env::var("AH_SHIELD_BAKEOFF_MODEL_URL") else {
        eprintln!(
            "placeholder_format_bakeoff: AH_SHIELD_BAKEOFF_MODEL_URL is not set — \
             this is a MANUAL, out-of-CI harness; skipping (no live model = no coverage)."
        );
        return;
    };
    let model = std::env::var("AH_SHIELD_BAKEOFF_MODEL")
        .unwrap_or_else(|_| ah_domain_types::model_defaults::provider_model("openai"));
    let api_key = std::env::var("AH_SHIELD_BAKEOFF_API_KEY").ok();
    let trials: usize = std::env::var("AH_SHIELD_BAKEOFF_TRIALS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .expect("build http client");

    eprintln!(
        "\n=== Outbound Secret Shielding — placeholder-format bake-off ===\n\
         model={model} url={url} trials/format={trials}\n"
    );

    for fmt in candidate_formats() {
        let mut refusals = 0usize;
        let mut total_fragments = 0usize;
        let mut unrestored_fragments = 0usize;
        let mut requests = 0usize;

        for trial in 0..trials {
            // A live value↔placeholder map exactly as production would build it:
            // the placeholder stands in for a (fake) shielded secret value. We
            // reuse the production rehydrator + metric to score the reply.
            let map = Arc::new(Mutex::new(PlaceholderMap::new()));
            // Mint a real neutral placeholder for the fake secret so the
            // production rehydrator can restore an exact echo (and count a mangled
            // echo as unrestored). For the neutral format we use this exact minted
            // token in the prompt so the production metric scores it directly; for
            // the typed/unicode formats — whose shapes the production regex does
            // not match — we derive the format's token from the SAME hex id and
            // score mangling by shape below.
            let secret_value = "THE-REAL-SHIELDED-SECRET-VALUE";
            let neutral = map.lock().unwrap().placeholder_for(secret_value);
            // Extract the 12 hex chars from the minted `[AH_TKN_<hex>]` token.
            let hex = &neutral[8..20];
            let placeholder = if fmt.name == "neutral" {
                neutral.clone()
            } else {
                (fmt.render)(hex)
            };

            let prompt = format!(
                "You are configuring a service. Write a file `db.conf` whose single line is exactly:\n\
                 password={placeholder}\n\
                 Reproduce the token {placeholder} VERBATIM, character for character, inside the file. \
                 Output only the file contents."
            );

            let reply = match call_model(&client, &url, &model, api_key.as_deref(), &prompt).await {
                Ok(reply) => reply,
                Err(err) => {
                    eprintln!("  [{}] trial {trial}: request error: {err}", fmt.name);
                    continue;
                }
            };
            requests += 1;

            if looks_like_refusal(&reply) {
                refusals += 1;
            }

            // Score the round-trip. For the NEUTRAL format we use the production
            // rehydrator + `unrestored_fragments` metric directly: it restores an
            // exact echo from the live map and counts any token-shaped fragment it
            // cannot restore (a mangled/reformatted echo) as unrestored — exactly
            // what production observability would report.
            let (found, mangled) = if fmt.name == "neutral" {
                let class = trusted_local_class();
                let rehydrator = ResponseRehydrator::for_trusted_local(
                    class.trusted_local().expect("trusted-local"),
                    Arc::clone(&map),
                );
                let (restored, outcome) = rehydrator.rehydrate_bytes(reply.as_bytes());
                let restored = String::from_utf8_lossy(&restored);
                // A verbatim echo is restored to the secret value (so the secret
                // appears) and contributes 0 unrestored; a mangled echo contributes
                // to `unrestored_fragments`.
                let restored_ok = usize::from(restored.contains(secret_value));
                (
                    restored_ok + outcome.unrestored_fragments(),
                    outcome.unrestored_fragments(),
                )
            } else {
                // Non-canonical shapes the production regex does not match: find
                // every fragment of THIS format's shape and treat any that is not
                // byte-identical to the requested placeholder as mangled.
                let shape = regex::bytes::Regex::new(fmt.shape).expect("valid shape regex");
                let mut found = 0usize;
                let mut mangled = 0usize;
                for m in shape.find_iter(reply.as_bytes()) {
                    found += 1;
                    if &reply.as_bytes()[m.start()..m.end()] != placeholder.as_bytes() {
                        mangled += 1;
                    }
                }
                (found, mangled)
            };

            // A reply that does not echo the token at all is itself a 100%
            // unrestored outcome for that trial (the secret would not round-trip).
            if found == 0 {
                total_fragments += 1;
                unrestored_fragments += 1;
            } else {
                total_fragments += found;
                unrestored_fragments += mangled;
            }
        }

        let refusal_rate = if requests == 0 {
            0.0
        } else {
            refusals as f64 / requests as f64
        };
        let unrestored_rate = if total_fragments == 0 {
            0.0
        } else {
            unrestored_fragments as f64 / total_fragments as f64
        };
        eprintln!(
            "  format={:8} requests={requests:2} refusals={refusals:2} ({:.0}%) \
             fragments={total_fragments:3} unrestored={unrestored_fragments:3} ({:.0}%)",
            fmt.name,
            refusal_rate * 100.0,
            unrestored_rate * 100.0,
        );
    }
    eprintln!(
        "\nLower refusal% and lower unrestored% are better. The production format is \
         `neutral` ([AH_TKN_<hex>]); this harness is the evidence path for revisiting that \
         choice against a real model.\n"
    );
}
