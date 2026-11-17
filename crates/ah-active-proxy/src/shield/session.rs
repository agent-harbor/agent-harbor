// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-session reversible tokenizer for department patterns.
//!
//! # Two rules the types enforce
//!
//! 1. **No plaintext in a map key, a log or a `Debug`.** Real values live only
//!    in [`Zeroizing`] buffers; the value-to-token index is keyed by a keyed
//!    hash of the value; `Debug` prints counts.
//! 2. **Rehydration needs a witness.** [`ShieldSession::rehydrate`] takes a
//!    `&TrustedLocalWitness`, which only a trusted-local session class can
//!    produce (`ah_config_types::session_trust`). A `third_party_no_store`
//!    session holds no such value, so for it the response-path un-shield is
//!    not refused, it is unrepresentable — the agent is a de-obfuscation
//!    oracle, and a flag check would be one `true` away from handing it
//!    cleartext. [`ShieldSession::rehydrate_for`] is the runtime-dispatch
//!    convenience for callers holding a `SessionTrustClass`; it returns a typed
//!    refusal for the untrusted class.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use ah_config_types::session_trust::{SessionTrustClass, TrustedLocalWitness};
use rand_core::{OsRng, RngCore};
use serde_json::Value;
use zeroize::{Zeroize, Zeroizing};

use super::{ShieldPattern, find_spans};

/// The largest text one call will scan.
///
/// Above it the call fails with [`ShieldError::InputTooLarge`] instead of
/// forwarding an unscanned body: `specs/Outbound-Secret-Shielding.md` § Modes
/// requires `strict` and every `third_party_no_store` session to block what it
/// cannot fully scan. 8 MiB is far above a prompt or a tool result and keeps
/// the detectors' worst case bounded.
pub const MAX_SHIELD_INPUT_BYTES: usize = 8 * 1024 * 1024;

/// How deep a JSON value may nest before the walk refuses it.
const MAX_JSON_DEPTH: usize = 128;

/// Token shape: `[AH_TKN_` + 12 lowercase hex + `]`, identical to the generic
/// engine's `PlaceholderMap` so one rehydrator recognises both.
const TOKEN_PREFIX: &str = "[AH_TKN_";
const TOKEN_HEX_LEN: usize = 12;
const TOKEN_LEN: usize = TOKEN_PREFIX.len() + TOKEN_HEX_LEN + 1;

/// JSON object keys whose string value is contact PII wholesale (HubSpot and
/// Salesforce property names, normalised by [`normalize_key`]).
const CRM_PII_KEYS: &[&str] = &[
    "firstname",
    "lastname",
    "fullname",
    "contactname",
    "phone",
    "phonenumber",
    "mobile",
    "mobilephone",
    "email",
    "emailaddress",
    "street",
    "streetaddress",
    "address",
];

/// JSON object keys whose string value is a signatory's identity wholesale
/// (DocuSign recipient and signer fields).
const SIGNATORY_KEYS: &[&str] = &[
    "signername",
    "signatory",
    "signatoryname",
    "recipientname",
    "signedby",
    "counterpartysignatory",
];

/// `signerName`, `signer_name` and `Signer-Name` are one key.
fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The per-session secret that makes tokens unpredictable and unlinkable
/// across sessions. Not derived from any shielded value.
pub struct TokenKey([u8; 32]);

impl TokenKey {
    /// A fresh key from OS entropy.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Self(bytes)
    }

    /// A key from fixed bytes, for deterministic tests only.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl Drop for TokenKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for TokenKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenKey(«redacted»)")
    }
}

/// A shield call could not safely complete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShieldError {
    /// The input exceeds [`MAX_SHIELD_INPUT_BYTES`]; nothing was scanned.
    InputTooLarge {
        /// The input length in bytes.
        len: usize,
    },
    /// A JSON value nests deeper than the walk's bound.
    JsonTooDeep,
}

impl fmt::Display for ShieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge { len } => write!(
                f,
                "shield_input_too_large: {len} bytes exceeds the {MAX_SHIELD_INPUT_BYTES}-byte \
                 scan bound; the body was not forwarded"
            ),
            Self::JsonTooDeep => f.write_str("shield_json_too_deep: refusing to walk the value"),
        }
    }
}

impl std::error::Error for ShieldError {}

/// Rehydration was requested for a session class that can never have it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RehydrationRefused {
    /// `third_party_no_store`: the agent never holds cleartext; values resolve
    /// only inside the out-of-process egress broker at the moment of use.
    ThirdPartyNoStore,
}

impl fmt::Display for RehydrationRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "shield_rehydration_refused: a third_party_no_store session never receives cleartext; \
             placeholders stay placeholders and resolve only inside the egress broker",
        )
    }
}

impl std::error::Error for RehydrationRefused {}

/// What one tokenize call did, as counts per pattern. Carries **no value**.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShieldReport {
    occurrences: BTreeMap<ShieldPattern, usize>,
}

impl ShieldReport {
    fn bump(&mut self, pattern: ShieldPattern) {
        *self.occurrences.entry(pattern).or_default() += 1;
    }

    /// Occurrences tokenized for `pattern`.
    pub fn count(&self, pattern: ShieldPattern) -> usize {
        self.occurrences.get(&pattern).copied().unwrap_or(0)
    }

    /// Total occurrences tokenized.
    pub fn total(&self) -> usize {
        self.occurrences.values().sum()
    }

    /// Per-pattern counts, in registry order.
    pub fn by_pattern(&self) -> impl Iterator<Item = (ShieldPattern, usize)> + '_ {
        self.occurrences.iter().map(|(p, n)| (*p, *n))
    }

    fn merge(&mut self, other: Self) {
        for (pattern, n) in other.occurrences {
            *self.occurrences.entry(pattern).or_default() += n;
        }
    }
}

/// The result of a rehydration pass.
#[derive(Debug, Eq, PartialEq)]
pub struct Rehydrated {
    /// The text with every known token replaced by its value. Zeroized on drop
    /// because it carries the real values.
    pub text: Zeroizing<String>,
    /// Tokens replaced.
    pub restored: usize,
    /// Token-shaped fragments with no entry in this session's map (the model
    /// invented or mangled one); left untouched and counted so mangling is
    /// observable.
    pub unrestored: usize,
}

/// Where the department walk gets the token for a detected value.
///
/// The registry's detectors and its JSON walk are one implementation; the map
/// a value is tokenized into is the caller's. [`ShieldSession`] keeps its own
/// map (the library's standalone tokenizer); the session's LLM proxy
/// implements this over the one `PlaceholderMap` its secret engine already
/// uses, so a department token and a secret token are minted into, and
/// restored from, the same map by the same rehydrator
/// (`specs/Outbound-Secret-Shielding.md` § Department pattern registry).
pub trait TokenMinter {
    /// The stable `[AH_TKN_<12 hex>]` token for `value`, minted on first
    /// sight. The same value must always get the same token for the session.
    fn token_for(&mut self, value: &str) -> String;
}

impl TokenMinter for ShieldSession {
    fn token_for(&mut self, value: &str) -> String {
        self.session_token_for(value)
    }
}

/// Whether `text` is exactly one `[AH_TKN_<12 lowercase hex>]` token.
pub fn is_token(text: &str) -> bool {
    text.len() == TOKEN_LEN && token_at(text.as_bytes(), 0)
}

/// Whether `text` contains a `[AH_TKN_<12 lowercase hex>]` token anywhere.
///
/// The Connector Tool Gateway asks this of a tool call's arguments in a
/// `third_party_no_store` session, where nothing can restore a token: a call
/// carrying one is refused rather than run on the placeholder
/// (`specs/Department-SaaS-Connectors.md` § Outbound Secret Shielding for
/// Department Data).
pub fn contains_token(text: &str) -> bool {
    !token_spans(text).is_empty()
}

/// Whether a well-formed token starts at byte `start` of `bytes`.
fn token_at(bytes: &[u8], start: usize) -> bool {
    let end = start + TOKEN_LEN;
    end <= bytes.len()
        && bytes[start..].starts_with(TOKEN_PREFIX.as_bytes())
        && bytes[end - 1] == b']'
        && bytes[start + TOKEN_PREFIX.len()..end - 1]
            .iter()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The byte ranges of every well-formed token in `text`, in order.
fn token_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut search = 0;
    while let Some(found) = text[search..].find(TOKEN_PREFIX) {
        let start = search + found;
        if token_at(bytes, start) {
            spans.push(start..start + TOKEN_LEN);
            search = start + TOKEN_LEN;
        } else {
            search = start + TOKEN_PREFIX.len();
        }
    }
    spans
}

/// Replace every value `patterns` detect in `text` with the token `minter`
/// gives it.
///
/// A span that overlaps a token already in the text is skipped: a token is
/// never tokenized again (a value the secret engine or an earlier turn already
/// replaced stays one token, and the token's hex can never be read as a
/// number). Fails closed with [`ShieldError::InputTooLarge`] rather than
/// scanning (or forwarding) an oversized text.
pub fn tokenize_text_with(
    text: &str,
    patterns: &[ShieldPattern],
    minter: &mut impl TokenMinter,
) -> Result<(String, ShieldReport), ShieldError> {
    if text.len() > MAX_SHIELD_INPUT_BYTES {
        return Err(ShieldError::InputTooLarge { len: text.len() });
    }
    let mut report = ShieldReport::default();
    let tokens = token_spans(text);
    let spans: Vec<_> = find_spans(text, patterns)
        .into_iter()
        .filter(|span| {
            !tokens
                .iter()
                .any(|token| span.range.start < token.end && token.start < span.range.end)
        })
        .collect();
    if spans.is_empty() {
        return Ok((text.to_string(), report));
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for span in spans {
        out.push_str(&text[cursor..span.range.start]);
        out.push_str(&minter.token_for(&text[span.range.clone()]));
        cursor = span.range.end;
        report.bump(span.pattern);
    }
    out.push_str(&text[cursor..]);
    Ok((out, report))
}

/// Tokenize every string leaf of a JSON value in place with `patterns`, and
/// every value whose object key names contact or signatory data (`email`,
/// `firstname`, `signerName`, …) wholesale, minting through `minter`.
///
/// Fails closed: a value nested deeper than 128 levels is
/// [`ShieldError::JsonTooDeep`] and a string leaf over
/// [`MAX_SHIELD_INPUT_BYTES`] is [`ShieldError::InputTooLarge`]; the caller
/// must then not forward the value. On an error the value may be partly
/// tokenized, which is why it must be dropped rather than sent.
pub fn tokenize_json_with(
    value: &mut Value,
    patterns: &[ShieldPattern],
    minter: &mut impl TokenMinter,
) -> Result<ShieldReport, ShieldError> {
    walk_json(value, patterns, minter, 0, None)
}

fn walk_json(
    value: &mut Value,
    patterns: &[ShieldPattern],
    minter: &mut impl TokenMinter,
    depth: usize,
    key_pattern: Option<ShieldPattern>,
) -> Result<ShieldReport, ShieldError> {
    if depth > MAX_JSON_DEPTH {
        return Err(ShieldError::JsonTooDeep);
    }
    let mut report = ShieldReport::default();
    match value {
        Value::String(text) => {
            // A value that is already exactly one token (an earlier turn's, or
            // the secret engine's) is not tokenized again.
            let keyed = key_pattern.filter(|_| !text.trim().is_empty() && !is_token(text.trim()));
            if let Some(pattern) = keyed {
                if text.len() > MAX_SHIELD_INPUT_BYTES {
                    return Err(ShieldError::InputTooLarge { len: text.len() });
                }
                let token = minter.token_for(text.trim());
                // Preserve surrounding whitespace so the structure is unchanged.
                let lead = text.len() - text.trim_start().len();
                let trail = text.len() - text.trim_end().len();
                let rebuilt = format!("{}{}{}", &text[..lead], token, &text[text.len() - trail..]);
                text.zeroize();
                *text = rebuilt;
                report.bump(pattern);
            } else {
                let (shielded, leaf) = tokenize_text_with(text, patterns, minter)?;
                if leaf.total() > 0 {
                    text.zeroize();
                    *text = shielded;
                    report.merge(leaf);
                }
            }
        }
        // A number under a structured PII key (`"phone": 4155550132`) is a
        // value too: the text detectors never see a JSON number, so the key
        // is the only signal. It becomes the same opaque string token.
        Value::Number(number) if key_pattern.is_some() => {
            let digits = Zeroizing::new(number.to_string());
            let token = minter.token_for(&digits);
            *value = Value::String(token);
            if let Some(pattern) = key_pattern {
                report.bump(pattern);
            }
        }
        // An array under a structured PII key (`"email": ["a@b.example"]`)
        // keeps the key's meaning for every element.
        Value::Array(items) => {
            for item in items {
                report.merge(walk_json(item, patterns, minter, depth + 1, key_pattern)?);
            }
        }
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                let normalized = normalize_key(key);
                let by_key = if patterns.contains(&ShieldPattern::ContractSignatoryPii)
                    && SIGNATORY_KEYS.contains(&normalized.as_str())
                {
                    Some(ShieldPattern::ContractSignatoryPii)
                } else if patterns.contains(&ShieldPattern::CrmContactPii)
                    && CRM_PII_KEYS.contains(&normalized.as_str())
                {
                    Some(ShieldPattern::CrmContactPii)
                } else {
                    None
                };
                report.merge(walk_json(item, patterns, minter, depth + 1, by_key)?);
            }
        }
        _ => {}
    }
    Ok(report)
}

struct Entry {
    value: Zeroizing<String>,
    token: String,
}

/// A reversible tokenizer for one session and one set of patterns.
pub struct ShieldSession {
    patterns: Vec<ShieldPattern>,
    token_key: TokenKey,
    value_index_key: [u8; 32],
    counter: u64,
    entries: Vec<Entry>,
    /// Keyed hash of a value to its entry, so the plaintext is never a map key.
    by_value: HashMap<[u8; 32], usize>,
    by_token: HashMap<String, usize>,
}

impl fmt::Debug for ShieldSession {
    /// Counts only: the map holds the real values.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShieldSession")
            .field(
                "patterns",
                &self.patterns.iter().map(|p| p.name()).collect::<Vec<_>>(),
            )
            .field("distinct_values", &self.entries.len())
            .finish()
    }
}

impl ShieldSession {
    /// A session applying `patterns`, minting tokens under `key`.
    pub fn new(patterns: Vec<ShieldPattern>, key: TokenKey) -> Self {
        let value_index_key = blake3::derive_key("ah department shield value index v1", &key.0);
        Self {
            patterns,
            token_key: key,
            value_index_key,
            counter: 0,
            entries: Vec::new(),
            by_value: HashMap::new(),
            by_token: HashMap::new(),
        }
    }

    /// The patterns this session applies.
    pub fn patterns(&self) -> &[ShieldPattern] {
        &self.patterns
    }

    /// How many distinct values have been tokenized.
    pub fn distinct_values(&self) -> usize {
        self.entries.len()
    }

    fn mint_token(&mut self) -> String {
        loop {
            self.counter += 1;
            let digest = blake3::keyed_hash(&self.token_key.0, &self.counter.to_le_bytes());
            let token = format!("{TOKEN_PREFIX}{}]", &digest.to_hex()[..TOKEN_HEX_LEN]);
            if !self.by_token.contains_key(&token) {
                return token;
            }
        }
    }

    /// The stable token for `value`, minted on first sight.
    fn session_token_for(&mut self, value: &str) -> String {
        let index = *blake3::keyed_hash(&self.value_index_key, value.as_bytes()).as_bytes();
        if let Some(existing) = self.by_value.get(&index) {
            return self.entries[*existing].token.clone();
        }
        let token = self.mint_token();
        let slot = self.entries.len();
        self.entries.push(Entry {
            value: Zeroizing::new(value.to_string()),
            token: token.clone(),
        });
        self.by_value.insert(index, slot);
        self.by_token.insert(token.clone(), slot);
        token
    }

    /// Replace every detected value in `text` with its token.
    ///
    /// Fails closed with [`ShieldError::InputTooLarge`] rather than scanning
    /// (or forwarding) an oversized body.
    pub fn tokenize_text(&mut self, text: &str) -> Result<(String, ShieldReport), ShieldError> {
        let patterns = self.patterns.clone();
        tokenize_text_with(text, &patterns, self)
    }

    /// Tokenize every string leaf of a JSON value in place, and every string
    /// **value** whose object key names contact or signatory data
    /// (`email`, `firstname`, `signerName`, …) wholesale — a structured field
    /// needs no heuristic to be recognised.
    pub fn tokenize_json(&mut self, value: &mut Value) -> Result<ShieldReport, ShieldError> {
        let patterns = self.patterns.clone();
        tokenize_json_with(value, &patterns, self)
    }

    /// Restore tokens in `text` to the values they stand for.
    ///
    /// The `&TrustedLocalWitness` is the whole access control: see the module
    /// documentation. There is no flag, and no other method, that restores a
    /// value.
    pub fn rehydrate(&self, _trusted_local: &TrustedLocalWitness, text: &str) -> Rehydrated {
        let bytes = text.as_bytes();
        let mut out = Zeroizing::new(String::with_capacity(text.len()));
        let (mut restored, mut unrestored) = (0, 0);
        let mut cursor = 0;
        let mut search = 0;
        while let Some(found) = text[search..].find(TOKEN_PREFIX) {
            let start = search + found;
            let end = start + TOKEN_LEN;
            if !token_at(bytes, start) {
                search = start + TOKEN_PREFIX.len();
                continue;
            }
            out.push_str(&text[cursor..start]);
            match self.by_token.get(&text[start..end]) {
                Some(slot) => {
                    out.push_str(&self.entries[*slot].value);
                    restored += 1;
                }
                None => {
                    out.push_str(&text[start..end]);
                    unrestored += 1;
                }
            }
            cursor = end;
            search = end;
        }
        out.push_str(&text[cursor..]);
        Rehydrated {
            text: out,
            restored,
            unrestored,
        }
    }

    /// [`Self::rehydrate`] for a caller holding a [`SessionTrustClass`]:
    /// restores for `trusted-local` and returns [`RehydrationRefused`] for
    /// `third-party-no-store`.
    pub fn rehydrate_for(
        &self,
        trust: &SessionTrustClass,
        text: &str,
    ) -> Result<Rehydrated, RehydrationRefused> {
        match trust {
            SessionTrustClass::TrustedLocal(witness) => Ok(self.rehydrate(witness, text)),
            SessionTrustClass::ThirdPartyNoStore(_) => Err(RehydrationRefused::ThirdPartyNoStore),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::run_logged;
    use ah_config_types::session_trust::ThirdPartyGrantPresence;

    fn session(patterns: &[ShieldPattern]) -> ShieldSession {
        ShieldSession::new(patterns.to_vec(), TokenKey::from_bytes([7; 32]))
    }

    fn trusted() -> SessionTrustClass {
        SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent)
    }

    fn untrusted() -> SessionTrustClass {
        SessionTrustClass::for_session(ThirdPartyGrantPresence::Present)
    }

    #[test]
    fn test_tokens_are_stable_opaque_and_reversible_for_a_trusted_session() {
        run_logged(
            "test_tokens_are_stable_opaque_and_reversible_for_a_trusted_session",
            |_| {
                let mut s = session(ShieldPattern::ALL);
                let text = "Pay DE89370400440532013000 for jane@acme.example; again DE89370400440532013000.";
                let (shielded, report) = s.tokenize_text(text).unwrap();
                assert!(!shielded.contains("DE89"), "{shielded}");
                assert!(!shielded.contains("jane@"), "{shielded}");
                assert_eq!(report.count(ShieldPattern::Iban), 2);
                assert_eq!(report.count(ShieldPattern::CrmContactPii), 1);
                // Stable per value: the two IBAN occurrences share one token.
                assert_eq!(s.distinct_values(), 2);
                let tokens: Vec<&str> = shielded.matches("[AH_TKN_").collect();
                assert_eq!(tokens.len(), 3);
                // The token is not derived from the value: a second session with a
                // different key maps the same IBAN to a different token.
                let mut other =
                    ShieldSession::new(vec![ShieldPattern::Iban], TokenKey::from_bytes([9; 32]));
                let (other_shielded, _) = other.tokenize_text("DE89370400440532013000").unwrap();
                assert!(!shielded.contains(&other_shielded));
                // Reversible with the trusted witness, byte-identically.
                let back = s.rehydrate_for(&trusted(), &shielded).unwrap();
                assert_eq!(back.text.as_str(), text);
                assert_eq!((back.restored, back.unrestored), (3, 0));
            },
        );
    }

    #[test]
    fn test_third_party_no_store_cannot_rehydrate() {
        run_logged("test_third_party_no_store_cannot_rehydrate", |_| {
            let mut s = session(ShieldPattern::ALL);
            let (shielded, _) = s.tokenize_text("EIN 12-3456789").unwrap();
            let refused = s.rehydrate_for(&untrusted(), &shielded).unwrap_err();
            assert_eq!(refused, RehydrationRefused::ThirdPartyNoStore);
            assert!(refused.to_string().contains("never receives cleartext"));
            // The refusal is not a flag: the only restoring method needs a
            // witness `SessionTrustClass::ThirdPartyNoStore` does not carry.
        });
    }

    #[test]
    fn test_unknown_or_mangled_tokens_are_left_and_counted() {
        run_logged(
            "test_unknown_or_mangled_tokens_are_left_and_counted",
            |_| {
                let mut s = session(&[ShieldPattern::Iban]);
                let (shielded, _) = s.tokenize_text("DE89370400440532013000").unwrap();
                let mangled =
                    format!("{shielded} [AH_TKN_ffffffffffff] [AH_TKN_nothex] [AH_TKN_12]");
                let back = s.rehydrate_for(&trusted(), &mangled).unwrap();
                assert_eq!(back.restored, 1);
                assert_eq!(back.unrestored, 1);
                assert!(back.text.contains("[AH_TKN_ffffffffffff]"));
                assert!(back.text.contains("[AH_TKN_nothex]"));
            },
        );
    }

    #[test]
    fn test_json_walk_covers_leaves_and_structured_keys() {
        run_logged("test_json_walk_covers_leaves_and_structured_keys", |_| {
            let mut s = session(ShieldPattern::ALL);
            let mut value = serde_json::json!({
                "contact": {"firstname": "Jane", "lastname": "Doe", "company": "Acme"},
                "recipients": [{"signerName": "Jane Doe", "note": "wire GB82WEST12345698765432"}],
                "stage": "negotiation",
                "amount": 4200
            });
            let report = s.tokenize_json(&mut value).unwrap();
            let rendered = value.to_string();
            for secret in ["Jane", "Doe", "GB82WEST"] {
                assert!(!rendered.contains(secret), "{secret} leaked: {rendered}");
            }
            // Non-PII fields (company, lifecycle stage, aggregate numbers) survive.
            assert!(
                rendered.contains("Acme")
                    && rendered.contains("negotiation")
                    && rendered.contains("4200")
            );
            assert_eq!(report.count(ShieldPattern::CrmContactPii), 2);
            assert_eq!(report.count(ShieldPattern::ContractSignatoryPii), 1);
            assert_eq!(report.count(ShieldPattern::Iban), 1);
            // "Jane" and "Jane Doe" are distinct values with distinct tokens.
            assert_eq!(s.distinct_values(), 4);
        });
    }

    /// A CRM API may return a phone number as a JSON number or an e-mail list as
    /// an array. The text detectors never see a number, so the structured key
    /// is the only signal: it must still be shielded, and an unrelated number
    /// (an aggregate) must not be.
    #[test]
    fn test_json_numbers_and_arrays_under_pii_keys_are_shielded() {
        run_logged(
            "test_json_numbers_and_arrays_under_pii_keys_are_shielded",
            |_| {
                let mut s = session(ShieldPattern::ALL);
                let mut value = serde_json::json!({
                    "contact": {"phone": 4155550132u64, "emails": 7},
                    "email": ["Jane", "jane.doe@acme.example"],
                    "deal_count": 4155550132u64,
                    "open_deals": 12
                });
                let report = s.tokenize_json(&mut value).unwrap();
                let rendered = value.to_string();
                for secret in ["Jane", "jane.doe", "4155550132"] {
                    // `deal_count` is an unrelated number and keeps its value.
                    let expected = usize::from(secret == "4155550132");
                    assert_eq!(
                        rendered.matches(secret).count(),
                        expected,
                        "{secret}: {rendered}"
                    );
                }
                assert!(rendered.contains("\"open_deals\":12"), "{rendered}");
                assert_eq!(report.count(ShieldPattern::CrmContactPii), 3);
                // The shielded number round-trips for a trusted-local session.
                let trusted = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
                let back = s.rehydrate_for(&trusted, &rendered).unwrap();
                assert!(
                    back.text.contains("\"phone\":\"4155550132\""),
                    "{}",
                    back.text.as_str()
                );
            },
        );
    }

    #[test]
    fn test_input_bounds_fail_closed() {
        run_logged("test_input_bounds_fail_closed", |_| {
            let mut s = session(ShieldPattern::ALL);
            let big = "a".repeat(MAX_SHIELD_INPUT_BYTES + 1);
            assert_eq!(
                s.tokenize_text(&big).unwrap_err(),
                ShieldError::InputTooLarge {
                    len: MAX_SHIELD_INPUT_BYTES + 1
                }
            );
            let at_limit = "a".repeat(MAX_SHIELD_INPUT_BYTES);
            assert!(s.tokenize_text(&at_limit).is_ok());
            let mut deep = Value::String("x".into());
            for _ in 0..(MAX_JSON_DEPTH + 2) {
                deep = Value::Array(vec![deep]);
            }
            assert_eq!(
                s.tokenize_json(&mut deep).unwrap_err(),
                ShieldError::JsonTooDeep
            );
        });
    }

    /// The walk mints through the caller's map: a minter that is not a
    /// `ShieldSession` (the LLM proxy's `PlaceholderMap`) receives every
    /// detected value once per distinct value, and a token already in the text
    /// is never tokenized again, as a leaf or as a structured field.
    #[test]
    fn test_walk_mints_through_the_callers_map_and_skips_existing_tokens() {
        run_logged(
            "test_walk_mints_through_the_callers_map_and_skips_existing_tokens",
            |_| {
                #[derive(Default)]
                struct Recording(Vec<String>);
                impl TokenMinter for Recording {
                    fn token_for(&mut self, value: &str) -> String {
                        let index = match self.0.iter().position(|v| v == value) {
                            Some(index) => index,
                            None => {
                                self.0.push(value.to_string());
                                self.0.len() - 1
                            }
                        };
                        format!("[AH_TKN_{index:012x}]")
                    }
                }
                let mut minter = Recording::default();
                // A token whose hex is all digits reads as a routing-number-sized
                // run; it must stay one token.
                let existing = "[AH_TKN_021000021000]";
                assert!(is_token(existing));
                let mut value = serde_json::json!({
                    "note": format!("IBAN DE89370400440532013000, prior {existing}"),
                    "email": existing,
                    "again": "DE89370400440532013000",
                });
                let report =
                    tokenize_json_with(&mut value, ShieldPattern::ALL, &mut minter).unwrap();
                assert_eq!(minter.0, vec!["DE89370400440532013000".to_string()]);
                assert_eq!(report.count(ShieldPattern::Iban), 2);
                assert_eq!(report.total(), 2);
                assert_eq!(value["email"], existing);
                assert!(value["note"].as_str().unwrap().ends_with(existing));
                assert!(contains_token(&value.to_string()));
                assert!(!contains_token("[AH_TKN_nothex] [AH_TKN_12]"));
                assert!(!is_token("[AH_TKN_021000021000] "));
            },
        );
    }

    #[test]
    fn test_debug_never_renders_a_value() {
        run_logged("test_debug_never_renders_a_value", |_| {
            let mut s = session(ShieldPattern::ALL);
            s.tokenize_text("jane@acme.example DE89370400440532013000").unwrap();
            let rendered = format!("{s:?} {:?}", TokenKey::from_bytes([1; 32]));
            assert!(
                !rendered.contains("jane@") && !rendered.contains("DE89"),
                "{rendered}"
            );
            assert!(rendered.contains("distinct_values: 2"));
        });
    }
}
