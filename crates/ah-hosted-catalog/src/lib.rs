// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generic hosted-catalog primitives, and the seam a commercial hosted
//! migrator plugs into.
//!
//! # Why this crate exists
//!
//! The one-shot hosted migrator (`ah-migrate`) is generic infrastructure: it
//! sequences the product migration, converges product-owned role/ACL posture,
//! and then hands off to the *commercial* hosted migration that applies the
//! platform's authoritative schema/RLS/role layer. Only that last step is
//! commercial. Before this crate existed, `ah-migrate` reached directly into
//! `platform/crates/ah-platform-api` for all five things it needed, which made
//! the published product workspace depend on the commercial one.
//!
//! Four of those five are not commercial at all:
//!
//! * [`PgNames`] — a schema/role naming scheme: eight strings and a
//!   placeholder substitution.
//! * [`quote_ident`] — PostgreSQL identifier validation and quoting.
//! * [`decode_kek`] / [`base64_decode_std`] — operator-string key decoding.
//! * [`OrgContextKey`] — a 32-byte secret holder with a redacting `Debug`.
//!
//! They live here, and `platform/` re-exports them so its own call sites are
//! unchanged.
//!
//! The fifth — applying the authoritative hosted schema — stays commercial,
//! reached through [`HostedPlatformMigrator`]. The product workspace declares
//! the trait and calls it; `platform/` implements it and owns the process that
//! wires the two together. The dependency edge therefore runs
//! platform → product only.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Catalog naming
// ---------------------------------------------------------------------------

/// PostgreSQL schema + role naming for a migration / boot-assertion run.
///
/// The commercial `rls.sql` is written with `@TOKEN@` placeholders (data
/// schema, org-context accessor schema, crypto schema/executor, and the four
/// role names). [`PgNames::production`] substitutes them with the historical
/// hosted names (`public`, `ah_security`, `ah_schema_owner`, `ah_request`,
/// `ah_worker`, `ah_maintenance`), so the executed SQL is byte-identical to the
/// previous hardcoded migration. Tests use [`PgNames::with_suffix`] to obtain
/// unique data/security schemas and four deployment roles without touching
/// `public` or production role names. All suffixes intentionally share the
/// cluster-global crypto executor, so every migration-bearing test binary is
/// serialized by the nextest resource group and completed fixtures must revoke
/// their edge through the guarded test cleanup primitive.
///
/// The substitution is pure renaming: the tenant-isolation semantics (FORCE
/// RLS, NOSUPERUSER/NOBYPASSRLS request roles, owner-bypass discipline) are
/// identical regardless of the concrete names chosen. That is exactly why this
/// type is generic rather than commercial — it names a catalog, it does not
/// decide any policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgNames {
    /// Data schema that holds the platform tables (production: `public`).
    pub schema: String,
    /// Schema holding the org-context accessor (production: `ah_security`).
    pub sec_schema: String,
    /// Database-local controlled schema holding pgcrypto (production and tests:
    /// `ah_crypto`). Extensions and schemas are database-local, so isolated
    /// schemas in one test database share this immutable/revoked catalog rather
    /// than trying to relocate pgcrypto per test schema.
    pub crypto_schema: String,
    /// Cluster-global NOLOGIN role with only crypto-schema USAGE and execution
    /// on the exact HMAC overload used by the signed context verifier.
    pub crypto_executor: String,
    /// NOLOGIN owner of tables + migrations (production: `ah_schema_owner`).
    pub owner: String,
    /// LOGIN request-serving role (production: `ah_request`).
    pub request: String,
    /// LOGIN background-worker role (production: `ah_worker`).
    pub worker: String,
    /// NOLOGIN audited cross-tenant role (production: `ah_maintenance`).
    pub maintenance: String,
}

impl PgNames {
    /// The historical hosted names. Substituting these into `rls.sql`
    /// reproduces the previous hardcoded migration verbatim.
    pub fn production() -> Self {
        Self {
            schema: "public".to_string(),
            sec_schema: "ah_security".to_string(),
            crypto_schema: "ah_crypto".to_string(),
            crypto_executor: "ah_crypto_executor".to_string(),
            owner: "ah_schema_owner".to_string(),
            request: "ah_request".to_string(),
            worker: "ah_worker".to_string(),
            maintenance: "ah_maintenance".to_string(),
        }
    }

    /// Per-run-unique names derived from `suffix` (e.g. a `nanos_counter`
    /// token). Migration fixtures get disjoint data/security schemas and four
    /// roles; teardown drops both schemas and those roles. The crypto schema
    /// keeps one database-local stable name and the executor role remains a
    /// cluster-global shared bootstrap object, so nextest serializes
    /// migration-bearing fixtures.
    pub fn with_suffix(suffix: &str) -> Self {
        Self {
            schema: format!("m0b_{suffix}"),
            sec_schema: format!("m0b_sec_{suffix}"),
            crypto_schema: "ah_crypto".to_string(),
            crypto_executor: "ah_crypto_executor".to_string(),
            owner: format!("m0b_owner_{suffix}"),
            request: format!("m0b_request_{suffix}"),
            worker: format!("m0b_worker_{suffix}"),
            maintenance: format!("m0b_maint_{suffix}"),
        }
    }

    /// Substitute the `@TOKEN@` placeholders in an embedded SQL script.
    ///
    /// The embedded scripts themselves are commercial and live in `platform/`;
    /// only the substitution is here, because the placeholder vocabulary is
    /// this type's own contract.
    pub fn render(&self, sql: &str) -> String {
        sql.replace("@SCHEMA@", &self.schema)
            .replace("@SEC_SCHEMA@", &self.sec_schema)
            .replace("@CRYPTO_SCHEMA@", &self.crypto_schema)
            .replace("@CRYPTO_EXECUTOR@", &self.crypto_executor)
            .replace("@OWNER@", &self.owner)
            .replace("@REQUEST@", &self.request)
            .replace("@WORKER@", &self.worker)
            .replace("@MAINT@", &self.maintenance)
    }
}

impl Default for PgNames {
    fn default() -> Self {
        Self::production()
    }
}

// ---------------------------------------------------------------------------
// Identifier quoting
// ---------------------------------------------------------------------------

/// An identifier that would have had to be spliced into SQL was refused.
///
/// The rejected identifier is part of the message because it is operator
/// configuration, never a credential: identifiers reach [`quote_ident`] from
/// [`PgNames`], which holds schema and role names only.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("refusing to SET ROLE to an unsafe identifier '{ident}'")]
pub struct UnsafeIdentifier {
    /// The identifier as supplied.
    pub ident: String,
}

/// Validate a PostgreSQL role/identifier and return it double-quoted so it can
/// be safely interpolated into a statement that cannot take a bind parameter
/// (e.g. `SET ROLE`). Accepts the identifier characters PostgreSQL allows for
/// an unquoted identifier plus the `m0b_*` test tokens
/// (`[A-Za-z_][A-Za-z0-9_]*`); anything else is rejected as a config error
/// rather than spliced into SQL.
///
/// The `!ident.is_empty()` conjunct below is **provably redundant** and kept
/// deliberately: the mutation census deleted it and nothing failed, because
/// `chars().next().is_some_and(..)` is already `false` for the empty string.
/// It stays as a readable statement of the first precondition rather than
/// leaving emptiness handled as a side effect of `Option::is_some_and`. Do not
/// try to "close" that survivor with a test — no input distinguishes the two
/// programs. Recorded here so the next reader does not re-litigate it.
pub fn quote_ident(ident: &str) -> Result<String, UnsafeIdentifier> {
    let valid = !ident.is_empty()
        && ident.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        return Err(UnsafeIdentifier {
            ident: ident.to_string(),
        });
    }
    Ok(format!("\"{ident}\""))
}

// ---------------------------------------------------------------------------
// Operator key decoding
// ---------------------------------------------------------------------------

/// Decode a 32-byte key encryption key from an operator-supplied string.
/// Accepts either lowercase/uppercase hex (64 chars) or standard base64 (44
/// chars with padding). Returns `None` for anything that does not decode to
/// exactly 32 bytes, so a caller can fail closed. Dependency-free so callers
/// stay lean.
pub fn decode_kek(raw: &str) -> Option<Vec<u8>> {
    let raw = raw.trim();
    // Try hex first (only when the length + alphabet match exactly).
    if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = Vec::with_capacity(32);
        let bytes = raw.as_bytes();
        for pair in bytes.chunks(2) {
            let hi = (pair[0] as char).to_digit(16)?;
            let lo = (pair[1] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
        }
        return Some(out);
    }
    // Otherwise try standard base64.
    let decoded = base64_decode_std(raw)?;
    (decoded.len() == 32).then_some(decoded)
}

/// Minimal standard-base64 decoder (RFC 4648, with padding). Returns `None` on
/// any invalid character / length. Kept dependency-free.
pub fn base64_decode_std(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let s = s.trim();
    if !s.len().is_multiple_of(4) || s.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let bytes = s.as_bytes();
    for chunk in bytes.chunks(4) {
        let pad = chunk.iter().filter(|&&c| c == b'=').count();
        let c0 = val(chunk[0])?;
        let c1 = val(chunk[1])?;
        let b0 = (c0 << 2) | (c1 >> 4);
        out.push(b0);
        if chunk[2] != b'=' {
            let c2 = val(chunk[2])?;
            out.push((c1 << 4) | (c2 >> 2));
            if chunk[3] != b'=' {
                let c3 = val(chunk[3])?;
                out.push((c2 << 6) | c3);
            }
        }
        if pad > 0 {
            break; // padding only valid in the final chunk
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Organization-context key
// ---------------------------------------------------------------------------

/// The organization-context secret was not exactly 32 bytes.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("organization-context key must be exactly 32 bytes")]
pub struct OrgContextKeyLength;

/// A 32-byte organization-context secret, held so that it can be handed across
/// the hosted-migration seam without ever being rendered.
///
/// The commercial side derives the HMAC signer used by the owner-controlled
/// database verifier from these bytes. The one-shot migrator only needs to
/// *carry* them, so this type deliberately exposes no signing operation — the
/// smallest thing the generic side can hold.
///
/// `Debug` redacts the key. There is no `Display`, no `Serialize` and no
/// `Clone`-into-`Vec` convenience beyond [`OrgContextKey::key_bytes`], whose
/// doc comment is the retention contract: callers must not log, serialize, or
/// retain the slice outside secret-bearing config.
#[derive(Clone, PartialEq, Eq)]
pub struct OrgContextKey {
    key: Arc<[u8; 32]>,
}

impl std::fmt::Debug for OrgContextKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgContextKey").field("key", &"[REDACTED]").finish()
    }
}

impl OrgContextKey {
    /// Construct from an exactly 32-byte deployment secret.
    pub fn new(key: &[u8]) -> Result<Self, OrgContextKeyLength> {
        let key: [u8; 32] = key.try_into().map_err(|_| OrgContextKeyLength)?;
        Ok(Self { key: Arc::new(key) })
    }

    /// Key bytes for the hosted-migration provisioning boundary. Callers must
    /// not log, serialize, or retain this slice outside secret-bearing config.
    pub fn key_bytes(&self) -> &[u8; 32] {
        &self.key
    }
}

// ---------------------------------------------------------------------------
// The commercial seam
// ---------------------------------------------------------------------------

/// Credentials and catalog scope for one hosted (commercial) migration.
///
/// This type intentionally contains no HTTP/JWT/serving configuration. The
/// product's one-shot migrator builds it from its migration-only environment,
/// hands it to a [`HostedPlatformMigrator`], and exits; no router or long-lived
/// pool is returned.
pub struct HostedMigrationRequest {
    /// Migration/owner PostgreSQL URL. This credential belongs only in the
    /// one-shot migration process.
    pub migration_url: String,
    /// Exactly 32-byte org-context secret. Provisioned with a bind parameter;
    /// never rendered into SQL or retained after the one-shot migration exits.
    pub org_context_key: OrgContextKey,
    /// `None` selects [`PgNames::production`]; tests use isolated names.
    pub names: Option<PgNames>,
}

/// A hosted migration failed.
///
/// Deliberately a single opaque payload rather than a structured error tree.
/// The implementor's own error type can quote the failing connection URL, and
/// the product side logs this value's `Display` before returning a cause-free
/// error of its own — so the contract is that the implementor has already
/// redacted anything credential-bearing when it builds this.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("{detail}")]
pub struct HostedMigrationRejection {
    /// Redacted, operator-facing description of the failure.
    pub detail: String,
}

impl HostedMigrationRejection {
    /// Build a rejection from an already-redacted description.
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

/// The commercial half of a hosted migration, as the product workspace sees it.
///
/// `platform/` implements this over its authoritative schema/RLS/role
/// migration. The product's one-shot migrator owns the *sequencing* — product
/// migration, product role/ACL convergence, hosted migration, re-convergence —
/// and reaches the commercial step only through this trait, so the published
/// workspace never names a commercial type.
///
/// Returned as a boxed future rather than via `async fn` so the trait stays
/// object-safe: the migrator travels inside
/// `MigrationConfig` as an `Arc<dyn HostedPlatformMigrator>`, so it must be
/// callable without generating a separate copy of the code per call site.
pub trait HostedPlatformMigrator: Send + Sync {
    /// Apply the authoritative hosted schema/RLS/role layer and verify the
    /// resulting catalog, without composing a serving cell or retaining a
    /// database pool.
    fn migrate_hosted_database<'a>(
        &'a self,
        request: HostedMigrationRequest,
    ) -> Pin<Box<dyn Future<Output = Result<(), HostedMigrationRejection>> + Send + 'a>>;
}

/// Compile-time proof that the seam stayed object-safe and that
/// `Arc<dyn HostedPlatformMigrator>` is still `Send + Sync`.
///
/// `MigrationConfig` carries an `Arc<dyn HostedPlatformMigrator>` and is moved
/// across `.await` points inside `run_migration`, which a tokio runtime can
/// only drive if the whole future is `Send`. Deleting `Send + Sync` from the
/// trait is therefore a real defect — and one no *runtime* test here can
/// observe: the mutation census deleted it and all 13 behavioural tests stayed
/// green. The line below is the sole catcher, MEASURED both ways: with the
/// trait bound deleted this crate fails to build with E0277 naming
/// `require_send_sync`; with this block deleted as well, the same mutant builds
/// clean and 13/13 tests pass.
///
/// Dropping `+ Send` from the returned future is also caught — but by
/// `tests::the_seam_is_object_safe_and_dispatches`, whose `impl` block then
/// mismatches the trait signature (E0053), NOT by anything here. A
/// `require_send_future::<dyn Future<..> + Send>()` call was tried and removed:
/// naming a type that already spells `+ Send` asserts nothing, and deleting
/// that line alone left the build at rc=0 with zero errors. Do not re-add it
/// under the impression it guards the future bound.
const _: fn() = || {
    fn require_send_sync<T: Send + Sync>() {}
    require_send_sync::<Arc<dyn HostedPlatformMigrator>>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_names_are_the_historical_hosted_names() {
        let names = PgNames::production();
        assert_eq!(names.schema, "public");
        assert_eq!(names.sec_schema, "ah_security");
        assert_eq!(names.crypto_schema, "ah_crypto");
        assert_eq!(names.crypto_executor, "ah_crypto_executor");
        assert_eq!(names.owner, "ah_schema_owner");
        assert_eq!(names.request, "ah_request");
        assert_eq!(names.worker, "ah_worker");
        assert_eq!(names.maintenance, "ah_maintenance");
        assert_eq!(PgNames::default(), names);
    }

    #[test]
    fn suffixed_names_share_only_the_database_local_crypto_catalog() {
        let a = PgNames::with_suffix("one");
        let b = PgNames::with_suffix("two");
        // Disjoint: a fixture must not be able to touch another's schema/roles.
        assert_ne!(a.schema, b.schema);
        assert_ne!(a.sec_schema, b.sec_schema);
        assert_ne!(a.owner, b.owner);
        assert_ne!(a.request, b.request);
        assert_ne!(a.worker, b.worker);
        assert_ne!(a.maintenance, b.maintenance);
        // Shared on purpose: pgcrypto is database-local, the executor role is
        // cluster-global, which is why migration fixtures are serialized.
        assert_eq!(a.crypto_schema, b.crypto_schema);
        assert_eq!(a.crypto_executor, b.crypto_executor);
        // And never production.
        assert_ne!(a.schema, PgNames::production().schema);
    }

    #[test]
    fn render_substitutes_every_placeholder_and_leaves_nothing_behind() {
        let names = PgNames::with_suffix("tok");
        let sql = "@SCHEMA@ @SEC_SCHEMA@ @CRYPTO_SCHEMA@ @CRYPTO_EXECUTOR@ \
                   @OWNER@ @REQUEST@ @WORKER@ @MAINT@";
        let rendered = names.render(sql);
        assert!(
            !rendered.contains('@'),
            "unsubstituted placeholder in {rendered}"
        );
        for expected in [
            &names.schema,
            &names.sec_schema,
            &names.crypto_schema,
            &names.crypto_executor,
            &names.owner,
            &names.request,
            &names.worker,
            &names.maintenance,
        ] {
            assert!(rendered.contains(expected.as_str()), "{expected} missing");
        }
    }

    #[test]
    fn render_of_production_names_is_the_historical_script() {
        // The byte-identity claim the production path relies on.
        assert_eq!(
            PgNames::production().render("set role @OWNER@; set search_path = @SCHEMA@"),
            "set role ah_schema_owner; set search_path = public"
        );
    }

    #[test]
    fn quote_ident_accepts_production_and_fixture_identifiers() {
        assert_eq!(quote_ident("public").unwrap(), "\"public\"");
        assert_eq!(
            quote_ident("ah_schema_owner").unwrap(),
            "\"ah_schema_owner\""
        );
        assert_eq!(quote_ident("m0b_request_7x").unwrap(), "\"m0b_request_7x\"");
        assert_eq!(quote_ident("_leading").unwrap(), "\"_leading\"");
    }

    #[test]
    fn quote_ident_refuses_everything_that_could_break_out_of_an_identifier() {
        for hostile in [
            "",                               // empty
            "1leading_digit",                 // must start alphabetic or underscore
            "has space",                      // whitespace
            "has-dash",                       // punctuation
            "quote\"inside",                  // the quote character itself
            "semi;colon",                     // statement terminator
            "ah_request; DROP SCHEMA public", // injection attempt
            "tab\tchar",
            "new\nline",
            // A non-ASCII letter: alphabetic to Unicode, not to
            // `is_ascii_alphanumeric`, which is the distinction the check
            // depends on. Written as an escape so the refused byte is explicit.
            "caf\u{e9}",
        ] {
            let error = quote_ident(hostile).expect_err("must refuse {hostile}");
            assert_eq!(error.ident, hostile);
            assert!(
                error.to_string().contains("unsafe identifier"),
                "message must name the refusal: {error}"
            );
        }
    }

    #[test]
    fn decode_kek_accepts_hex_and_base64_32_bytes() {
        let hex32 = "0".repeat(64);
        assert_eq!(decode_kek(&hex32), Some(vec![0u8; 32]));
        let b64_32 = format!("{}=", "A".repeat(43));
        assert_eq!(decode_kek(&b64_32), Some(vec![0u8; 32]));
        assert_eq!(decode_kek("deadbeef"), None);
        assert_eq!(decode_kek("not base64 or hex !!"), None);
    }

    #[test]
    fn decode_kek_is_case_insensitive_hex_and_rejects_near_misses() {
        let lower = "ab".repeat(32);
        let upper = "AB".repeat(32);
        assert_eq!(decode_kek(&lower), decode_kek(&upper));
        assert_eq!(decode_kek(&lower).unwrap().len(), 32);
        // 63 and 65 hex chars are not a 32-byte key.
        assert_eq!(decode_kek(&"a".repeat(63)), None);
        assert_eq!(decode_kek(&"a".repeat(65)), None);
        // Base64 that decodes to the wrong length fails closed.
        assert_eq!(decode_kek("AAAA"), None);
        // Surrounding whitespace is an operator-file artifact, not a value.
        assert_eq!(decode_kek(&format!("  {lower}\n")), decode_kek(&lower));
    }

    #[test]
    fn base64_decode_std_refuses_the_empty_string_rather_than_decoding_it_to_nothing() {
        // `base64_decode_std` is public, so this is its own contract and not
        // only `decode_kek`'s: without the explicit empty guard, `"".len() % 4
        // == 0` passes the length check, the chunk loop runs zero times, and
        // the caller gets `Some(vec![])` — an empty key that decoded
        // "successfully". `decode_kek` happens to reject that on its 32-byte
        // gate, which is exactly why this needs asserting here rather than
        // through it. Found by the mutation census: deleting the guard left
        // every other test green.
        assert_eq!(base64_decode_std(""), None);
        assert_eq!(base64_decode_std("   "), None);
        // A non-multiple of four is refused for a different reason; keep both
        // refusals pinned so one cannot be deleted in favour of the other.
        assert_eq!(base64_decode_std("AAA"), None);
        // Positive control: four characters really do decode to three bytes.
        assert_eq!(base64_decode_std("AAAA"), Some(vec![0u8; 3]));
    }

    #[test]
    fn org_context_key_round_trips_exactly_32_bytes_and_redacts() {
        let raw: Vec<u8> = (0u8..32).collect();
        let key = OrgContextKey::new(&raw).expect("32 bytes accepted");
        assert_eq!(key.key_bytes().as_slice(), raw.as_slice());

        let rendered = format!("{key:?}");
        assert!(rendered.contains("[REDACTED]"), "{rendered}");
        // The actual secret must not be recoverable from Debug output. Byte 31
        // is 0x1f; its decimal spelling "31" would appear in a derived Debug.
        assert!(
            !rendered.contains("31"),
            "Debug leaked key material: {rendered}"
        );
    }

    #[test]
    fn org_context_key_fails_closed_on_any_other_length() {
        for len in [0usize, 1, 16, 31, 33, 64] {
            assert_eq!(
                OrgContextKey::new(&vec![7u8; len]),
                Err(OrgContextKeyLength),
                "length {len} must be refused"
            );
        }
    }

    #[test]
    fn rejection_display_is_exactly_the_supplied_detail() {
        let rejection = HostedMigrationRejection::new("platform catalog unsafe");
        assert_eq!(rejection.to_string(), "platform catalog unsafe");
    }

    /// The seam must be usable as a trait object, because the migrator travels
    /// inside `MigrationConfig` as `Arc<dyn HostedPlatformMigrator>`. This is a
    /// compile-time proof: if the trait ever stops being object-safe, this test
    /// stops building.
    #[test]
    fn the_seam_is_object_safe_and_dispatches() {
        struct Recording;
        impl HostedPlatformMigrator for Recording {
            fn migrate_hosted_database<'a>(
                &'a self,
                request: HostedMigrationRequest,
            ) -> Pin<Box<dyn Future<Output = Result<(), HostedMigrationRejection>> + Send + 'a>>
            {
                Box::pin(async move {
                    // Everything the commercial side needs arrived intact.
                    assert_eq!(request.migration_url, "postgres://owner@h/db");
                    assert_eq!(request.org_context_key.key_bytes(), &[9u8; 32]);
                    assert_eq!(request.names.unwrap().schema, "m0b_seam");
                    Err(HostedMigrationRejection::new("refused"))
                })
            }
        }

        let migrator: Arc<dyn HostedPlatformMigrator> = Arc::new(Recording);
        let request = HostedMigrationRequest {
            migration_url: "postgres://owner@h/db".to_string(),
            org_context_key: OrgContextKey::new(&[9u8; 32]).unwrap(),
            names: Some(PgNames::with_suffix("seam")),
        };
        let outcome = futures_lite_block_on(migrator.migrate_hosted_database(request));
        assert_eq!(outcome, Err(HostedMigrationRejection::new("refused")));
    }

    /// Minimal executor so this crate needs no async runtime dependency. The
    /// future under test never yields to a reactor.
    fn futures_lite_block_on<F: Future>(future: F) -> F::Output {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

        static WOKE: AtomicBool = AtomicBool::new(false);
        fn clone(_: *const ()) -> RawWaker {
            raw()
        }
        fn wake(_: *const ()) {
            WOKE.store(true, Ordering::SeqCst);
        }
        fn raw() -> RawWaker {
            RawWaker::new(
                std::ptr::null(),
                &RawWakerVTable::new(clone, wake, wake, |_| {}),
            )
        }
        let waker = unsafe { Waker::from_raw(raw()) };
        let mut context = Context::from_waker(&waker);
        let mut future = Box::pin(future);
        loop {
            match future.as_mut().poll(&mut context) {
                Poll::Ready(value) => return value,
                Poll::Pending => {
                    assert!(
                        WOKE.swap(false, Ordering::SeqCst),
                        "the seam test future must not need a reactor"
                    );
                }
            }
        }
    }
}
