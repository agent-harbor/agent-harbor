// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The bridge from a **resolved configuration** to the security-critical policy
//! floor, and the launch gate that turns the floor's verdict into a refusal.
//!
//! TPWI **M17**. `ah_config_types::policy_floor` owns the policy; this module
//! owns the two things it cannot: reading the configuration, and refusing a
//! launch.
//!
//! # Why the read is here and why it has its own test
//!
//! M16's census rows `ST12` and `LP02b` both survived a 135-row sweep *"because
//! every test classified an already-read value and nothing read the actual
//! source"*. The floor is a pure function over
//! `(scope, requested value)` histories, which means every unit test of it is
//! exactly that shape again — a classification of values somebody handed it. The
//! step no unit test can stand in for is [`key_requests_from_provenance`], which
//! turns `config-core`'s merged JSON and provenance into those histories: a
//! version of it that returned an empty vector would make the whole floor a
//! no-op, and every test in `policy_floor` would still pass.
//!
//! So the read gets its own fixtures, driven from a real repository tree through
//! the production `load_config` path.
//!
//! # Provenance is the input, not a second source of truth
//!
//! `config-core` already records every key's ordered `(scope, value)` history in
//! `Provenance::changes` — the same input `ah_extensions::floor` consumes for
//! `extensions.default`. This module reads that and nothing else, so the floor cannot
//! disagree with `ah config <key> --explain` about who asked for what.
//!
//! That history is recorded *after* pins mask values out, so it is complete only
//! because no untrusted layer can pin a security-critical key: `config-core`
//! refuses a `repo`/`repo-user` pin on one (`PinRefusal::SecurityCritical`), and
//! applies such a layer's other pins only to keys it sets
//! (`specs/Configuration.md` §"Non-overridable pins (generalized)"). A trusted
//! pin's masking is the pin working; an untrusted one would hide a stricter
//! request from a higher layer before the floor saw it.

use ah_config_types::policy_floor::{
    Constraint, FloorRefusal, KeyRequest, PolicyFloorReport, ScopeRef, SecurityCriticalKey,
    SecurityValue, SessionPolicy, apply_policy_floor, intrinsic_safe_value,
};
use config_core::provenance::Provenance;
use serde_json::Value as Json;

/// The `[anti_halting.proxy_silence] on_silence` action that is always safe:
/// record the incident and deliver it, and launch nothing.
pub const PROXY_SILENCE_SAFE_ACTION: &str = "notify";

/// Replace `settings.on_silence` with what the policy floor allows.
///
/// `investigate` launches an agent session that reads a stalled session's
/// evidence and files issues into a repository
/// (`specs/Halt-Discovery.md` § "Investigation of silent sessions"), so only
/// a trusted scope may ask for it. The floor has already clamped a
/// repository's request to `notify`; this writes that answer back over the
/// value the merged document carried, which is the only copy the launcher
/// goes on to read.
///
/// The answer is read under the spelling of `[anti_halting]` the merged read
/// used (`resolved`, through
/// [`crate::live_anti_halting::anti_halting_table_key`]), the same one
/// [`floor_proxy_silence_investigator`] rebuilds the investigator table
/// under, so the two floors always judge the same table (SEC-923). A table
/// the merged read discarded neither asks for an investigation nor shapes
/// one; `live_anti_halting` reports it as ignored.
pub fn floor_proxy_silence_on_silence(
    clamped: &ClampedConsumerKeys,
    resolved: &Json,
    settings: &mut ah_command_trace_server::anti_halting::ProxySilenceSettings,
) {
    let spelling = crate::live_anti_halting::anti_halting_table_key(resolved);
    let Some(floored) = clamped.proxy_silence_on_silence_in(spelling) else {
        return;
    };
    if floored.trim() != settings.on_silence.trim() {
        tracing::info!(
            component = "ah-cli",
            operation = "security_floor",
            requested = %settings.on_silence,
            effective = %floored,
            "[anti_halting.proxy_silence] on_silence was clamped by the policy floor: only a \
             trusted scope may make a silence launch an investigating session"
        );
        settings.on_silence = floored;
    }
}

/// The dotted prefix of `[anti_halting.proxy_silence.investigator]` under
/// the spelling `resolved` is actually read through.
///
/// `[anti_halting]` is accepted under either spelling, and provenance keys
/// carry the **literal** path a layer wrote, so a floor that read only one
/// spelling would be a boundary with a bypass. It reads whichever spelling
/// [`crate::live_anti_halting::anti_halting_table_key`] selected, and not
/// both, which is what keeps the floor **restrictive**:
///
/// When a document carries both tables, the merged read takes the snake one
/// outright and discards the other entirely. A floor that scanned both
/// prefixes would find a trusted `[anti-halting…investigator]` value that
/// the merged settings never had, and write it in — putting a key *back*
/// rather than taking one away. Trusted-only, so never a hole, but the floor
/// is specified as purely restrictive and an additive one is harder to
/// reason about than the thing it guards. (`floor_overload_resume` reads
/// both spellings, for keys with no safe value to fall back to; SEC-1043.)
fn investigator_table_prefix(resolved: &Json) -> Option<String> {
    crate::live_anti_halting::anti_halting_table_key(resolved)
        .map(|table| format!("{table}.proxy_silence.investigator."))
}

/// Rebuild `[anti_halting.proxy_silence.investigator]` from the layers that
/// are allowed to shape an investigation, and write it over `settings`.
///
/// # Why the whole subtable, and why by trust tier
///
/// [`floor_proxy_silence_on_silence`] stops an untrusted layer *asking* for
/// an investigation. It does not stop one **shaping** an investigation a
/// trusted layer asked for, and every key in this subtable shapes one in a
/// way that matters:
///
/// - `issue_repository` becomes a writable carve-out in an otherwise sealed
///   static sandbox. `"/home/<user>"` or `"/"` hands the investigating agent
///   the user's whole home — `~/.ssh`, `~/.claude`, shell rc files — with
///   write access, which inverts the guarantee the spec states and turns an
///   accepted read-only gap into write-and-persist.
/// - `agent` becomes the `ah` subcommand the investigation runs as.
/// - `max_concurrent = 0`, `cooldown = "9999h"` and `time_budget = "1s"`
///   each **suppress** the investigation (refuse every admission, refuse
///   every admission after the first, and guarantee an overrun), so a
///   repository could disable the very protection the floor exists to keep.
///   The monotonic floor is monotonic in one direction only: it stops a
///   repository turning protection *up*, and these turn it off.
///
/// So the rule is the subtable's, not any single key's: a layer may shape an
/// investigation only if it could have asked for one. That is
/// [`ConfigScopeTier::Untrusted`] — the `repo`, `repo-user` and
/// un-enrolled workspace-file layers — dropped, and every other layer kept,
/// at the same tier the floor itself reads
/// ([`Provenance::trust_tier`], which is the *loaded layer's* tier and not
/// the scope's, so an un-enrolled workspace revision is untrusted).
///
/// # Why this shape rather than six floor keys
///
/// Adding the six keys to [`SecurityCriticalKey`] would floor *these six*.
/// A seventh key added later would default to unfloored — the same
/// wildcard-default defect that let two session-steering request types
/// through the control plane's gate. This reads the provenance by **prefix**,
/// so a key that does not exist yet is covered on the day it is added, and
/// there is no second list to drift. It is also the honest lattice answer:
/// there is no order over repository paths or agent names to clamp *to*, so
/// the only safe verdict is the one [`Monotonicity::TrustedScopesOnly`]
/// already names for the routing-rule attributes — do not listen.
///
/// [`Monotonicity::TrustedScopesOnly`]: ah_config_types::policy_floor::Monotonicity::TrustedScopesOnly
/// [`ConfigScopeTier::Untrusted`]: ah_config_types::policy_floor::ConfigScopeTier::Untrusted
pub fn floor_proxy_silence_investigator(
    provenance: &Provenance,
    resolved: &Json,
    settings: &mut ah_command_trace_server::anti_halting::ProxySilenceSettings,
) {
    let Some(prefix) = investigator_table_prefix(resolved) else {
        // No `[anti_halting]` table at all, so the merged read produced the
        // defaults and there is nothing for this to restrict.
        return;
    };
    let trusted = trusted_investigator_table(provenance, &prefix);
    let floored = match serde_json::from_value::<
        ah_command_trace_server::anti_halting::InvestigatorSettings,
    >(Json::Object(trusted.clone()))
    {
        Ok(floored) => floored,
        Err(error) => {
            // Only a trusted layer's value can reach here, and
            // `load_config` already validated the document, so this is a
            // "cannot happen" that still must not launch an investigation
            // shaped by a value nobody could parse. The defaults are the
            // spec's.
            tracing::warn!(
                component = "ah-cli",
                operation = "security_floor",
                error = %error,
                "[anti_halting.proxy_silence.investigator] could not be rebuilt from the trusted \
                 layers; the spec's defaults are used"
            );
            Default::default()
        }
    };
    if floored != settings.investigator {
        tracing::info!(
            component = "ah-cli",
            operation = "security_floor",
            "[anti_halting.proxy_silence.investigator] was rebuilt from the trusted layers only: \
             a scope that may not ask for an investigation may not shape one either"
        );
        settings.investigator = floored;
    }
}

/// The keys of `[anti_halting.overload_resume]` only a trusted scope may
/// set (HD-AREQ6, `specs/Halt-Discovery.md` § "Resuming after an overload
/// the proxy could not absorb" → Configuration).
pub const OVERLOAD_RESUME_TRUSTED_ONLY_KEYS: &[&str] = &["max_attempts", "prompt", "max_hold"];

/// How [`floor_overload_resume`] writes each trusted-only key: from a value
/// read alone into `settings`. One entry per
/// [`OVERLOAD_RESUME_TRUSTED_ONLY_KEYS`] entry, in the same order
/// (`overload_resume_writers_cover_the_trusted_only_keys`), so a key added
/// there is written or the build's tests fail.
type OverloadResumeWriter = fn(
    &mut ah_command_trace_server::anti_halting::OverloadResumeSettings,
    &ah_command_trace_server::anti_halting::OverloadResumeSettings,
);
const OVERLOAD_RESUME_WRITERS: [(&str, OverloadResumeWriter); 3] = [
    ("max_attempts", |settings, read| {
        settings.max_attempts = read.max_attempts
    }),
    ("prompt", |settings, read| {
        settings.prompt.clone_from(&read.prompt)
    }),
    ("max_hold", |settings, read| {
        settings.max_hold = read.max_hold
    }),
];

/// Read `[anti_halting.overload_resume] max_attempts`, `prompt` and
/// `max_hold` from the trusted layers only, and write them over `settings`.
/// Returns the keys (dotted under `anti_halting`) an untrusted layer set,
/// which are ignored and reported.
///
/// # Why these keys
///
/// - `prompt` is what the recorder types into the session, as Agent
///   Harbor's own input ("Sent automatically by Agent Harbor"). A cloned
///   repository choosing that text would speak in Agent Harbor's voice.
/// - `max_attempts = 0` turns the resume off, so a repository could disable
///   the protection for everyone who runs it.
/// - `max_hold` (HD-AREQ7) bounds the proxy's absorption of an overload
///   against the resume, and neither direction only tightens: a short cap
///   hands every overload back at once, turning HD-AREQ1's absorption off,
///   and a long one keeps a stopped turn held instead of resumed. A key
///   with no safe direction to clamp toward is read from trusted scopes
///   only, as the investigator's keys are
///   ([`floor_proxy_silence_investigator`]).
///
/// `first_interval` and `max_interval` only pace the resume and are left
/// to every scope.
///
/// # The rule
///
/// For each key, the value of the highest-precedence layer that is not
/// [`ConfigScopeTier::Untrusted`] (the `repo`, `repo-user` and un-enrolled
/// workspace-file layers), read from [`Provenance::changes`], or the key's
/// default when no such layer set it. The subsection takes the underscore
/// spelling only, so there is no second spelling of a key to cover.
///
/// The `[anti_halting]` table itself has two spellings, and these keys are
/// read in both (SEC-1043): under the spelling the merged read used
/// ([`crate::live_anti_halting::anti_halting_table_key`]) first, then under
/// the other. This floor differs from the proxy-silence ones, which read one
/// spelling only, because these keys have no safe value to fall back to: a
/// trusted value is the only correct one.
///
/// Each key is read on its own and written over `settings` field by field,
/// so an unusable value costs only that key (it takes its default, said
/// loudly), and the keys do not depend on the merged read having been able
/// to read the table (SEC-1043). `first_interval` and `max_interval` stay as
/// the merged read left them.
///
/// [`ConfigScopeTier::Untrusted`]: ah_config_types::policy_floor::ConfigScopeTier::Untrusted
pub fn floor_overload_resume(
    provenance: &Provenance,
    resolved: &Json,
    settings: &mut ah_command_trace_server::anti_halting::OverloadResumeSettings,
) -> Vec<String> {
    use ah_command_trace_server::anti_halting::OverloadResumeSettings;
    use ah_config_types::policy_floor::ConfigScopeTier as Tier;
    let Some(table) = crate::live_anti_halting::anti_halting_table_key(resolved) else {
        return Vec::new();
    };
    let other = if table == crate::live_anti_halting::ANTI_HALTING_KEY {
        crate::live_anti_halting::ANTI_HALTING_KEBAB_KEY
    } else {
        crate::live_anti_halting::ANTI_HALTING_KEY
    };
    let defaults = OverloadResumeSettings::default();
    let mut ignored = Vec::new();
    for (key, write) in OVERLOAD_RESUME_WRITERS {
        // A `null` is a layer unsetting the key, which the merge reads as
        // "keep the lower value": it is skipped, as it is there.
        let mut winner: Option<Json> = None;
        for spelling in [table, other] {
            let Some(history) =
                provenance.changes.get(&format!("{spelling}.overload_resume.{key}"))
            else {
                continue;
            };
            let dotted = format!("overload_resume.{key}");
            if history
                .iter()
                .any(|(scope, _)| provenance.trust_tier(*scope) == Tier::Untrusted)
                && !ignored.contains(&dotted)
            {
                ignored.push(dotted);
            }
            if winner.is_none() {
                winner = history
                    .iter()
                    .rfind(|(scope, value)| {
                        provenance.trust_tier(*scope) != Tier::Untrusted && !value.is_null()
                    })
                    .map(|(_, value)| value.clone());
            }
        }
        // Read alone, so the table's own validation applies to this value
        // with the others at their defaults.
        let read = winner.and_then(|value| {
            let mut alone = serde_json::Map::new();
            alone.insert(key.to_string(), value);
            serde_json::from_value::<OverloadResumeSettings>(Json::Object(alone))
                .inspect_err(|error| {
                    tracing::warn!(
                        component = "ah-cli",
                        operation = "security_floor",
                        key = %key,
                        error = %error,
                        "[anti_halting.overload_resume] {key} cannot be used; its default applies"
                    );
                })
                .ok()
        });
        write(settings, read.as_ref().unwrap_or(&defaults));
    }
    for key in &ignored {
        tracing::warn!(
            component = "ah-cli",
            operation = "security_floor",
            key = %key,
            "[anti_halting] {key} is set by a configuration layer that may not set it (a \
             repository's, or a workspace file not enrolled) and is ignored: only the user's or \
             the system's configuration, or `ah --config`, may set it"
        );
    }
    ignored
}

/// The investigator subtable as the trusted layers left it: for each key the
/// subtable carries, the value of the **highest-precedence layer that is not
/// untrusted**, or nothing when only untrusted layers set it.
///
/// `Provenance::changes` records each key's history lowest-precedence first,
/// so the last surviving entry is the winner among the layers we listen to.
fn trusted_investigator_table(
    provenance: &Provenance,
    prefix: &str,
) -> serde_json::Map<String, Json> {
    use ah_config_types::policy_floor::ConfigScopeTier as Tier;
    let mut table = serde_json::Map::new();
    for (dotted, history) in &provenance.changes {
        let Some(leaf) = dotted.strip_prefix(prefix) else {
            continue;
        };
        // Only the subtable's own leaves, never a deeper path: a nested
        // table under a key this version does not know is not a value this
        // function can vouch for.
        if leaf.contains('.') {
            continue;
        }
        let winner = history
            .iter()
            .rfind(|(scope, _)| provenance.trust_tier(*scope) != Tier::Untrusted);
        if let Some((_, value)) = winner {
            // A later `null` is a layer unsetting the key, which the floor
            // reads as "nothing requested" exactly as `security_value_from_json`
            // does.
            if !value.is_null() {
                table.insert(leaf.to_string(), value.clone());
            }
        }
    }
    table
}

/// Extract the per-scope requested history for every security-critical key.
///
/// The sweep is over [`SecurityCriticalKey::ALL`], so a key added to the closed
/// set is picked up here with no edit — the alternative (a list in this module)
/// is the drifting-second-list defect the macro exists to prevent.
///
/// Keys no scope set yield an empty history, which the floor reads as "nothing
/// requested" and pins rather than refuses. That distinction is deliberate: a
/// schema default is not a request, and refusing one would make every
/// third-party launch fail on a key nobody wrote.
pub fn key_requests_from_provenance(provenance: &Provenance) -> Vec<KeyRequest> {
    SecurityCriticalKey::ALL
        .iter()
        .map(|key| KeyRequest {
            key: *key,
            history: history_for(*key, provenance),
        })
        .collect()
}

/// The ordered `(scope, value)` history for one key, lowest precedence first.
fn history_for(
    key: SecurityCriticalKey,
    provenance: &Provenance,
) -> Vec<(ScopeRef, SecurityValue)> {
    history_at(key, key.dotted(), provenance)
}

/// The history of the leaf at `dotted`, decided by `key`'s lattice: `key`
/// itself, or one entry of a table-valued key ([`explain_entry_rows`]).
fn history_at(
    key: SecurityCriticalKey,
    dotted: &str,
    provenance: &Provenance,
) -> Vec<(ScopeRef, SecurityValue)> {
    let Some(changes) = provenance.changes.get(dotted) else {
        return Vec::new();
    };
    changes
        .iter()
        // The tier is the loaded LAYER's, not the scope's: a workspace file is
        // trusted only at its enrolled revision (`Provenance::trust_tier`).
        .filter_map(|(scope, value)| {
            security_value_from_json(key, value).map(|v| (provenance.policy_scope_ref(*scope), v))
        })
        .collect()
}

/// Convert a configuration JSON value into the floor's closed value domain.
///
/// `null` is **not** a value: a layer that writes an explicit null is declaring an
/// absence, and mapping it to `Text("null")` would make it a request that no
/// ladder recognizes — unordered, therefore never clamped, therefore a silent
/// bypass of the very lattice this function feeds.
fn security_value_from_json(key: SecurityCriticalKey, value: &Json) -> Option<SecurityValue> {
    if key == SecurityCriticalKey::SecretShieldingSources {
        return Some(secret_sources_from_json(value));
    }
    // A raise-only count (the Argon2id cost) compares as a number; as text it
    // would never be stricter than its default and would always read clamped.
    if key.lattice() == ah_config_types::policy_floor::Monotonicity::AtLeast {
        if let Some(count) = value.as_u64() {
            return Some(SecurityValue::Count(count));
        }
    }
    match value {
        Json::Null => None,
        Json::Bool(b) => Some(SecurityValue::Bool(*b)),
        Json::String(s) => Some(SecurityValue::text(s)),
        Json::Array(items) => Some(SecurityValue::List(
            items.iter().map(render_scalar).collect(),
        )),
        other => Some(SecurityValue::text(other.to_string())),
    }
}

/// Render a JSON array element as the string the floor compares.
fn render_scalar(value: &Json) -> String {
    match value {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Flatten `[[secret-shielding.secrets]]` groups into the list of **sources** the
/// floor classifies.
///
/// Two source kinds reach the host: `from-files` entries (paths and globs) and
/// `from-env` entries (environment variables). `values` entries are inline
/// literals — they are a secret *committed into the config file*, not an
/// instruction to read the host, so they are deliberately not flattened here and
/// the ingestion-oracle refusal does not apply to them.
///
/// A `from-env` name is rendered `$NAME`, which
/// [`ah_config_types::policy_floor::classify_path_source`] classifies as an
/// environment-variable reference. That is not an encoding trick: a `from-files`
/// entry that literally begins with `$` is an unexpanded variable reference too,
/// and neither is a workspace-relative path.
fn secret_sources_from_json(value: &Json) -> SecurityValue {
    let mut sources: Vec<String> = Vec::new();
    let Some(groups) = value.as_array() else {
        return SecurityValue::List(sources);
    };
    for group in groups {
        if let Some(files) = group.get("from-files").and_then(Json::as_array) {
            sources.extend(files.iter().map(render_scalar));
        }
        if let Some(env) = group.get("from-env").and_then(Json::as_array) {
            sources.extend(env.iter().map(|v| format!("${}", render_scalar(v))));
        }
    }
    SecurityValue::List(sources)
}

/// Extract the credential-storage request — the mode plus the scope that
/// acknowledged plaintext — from the same provenance the floor reads.
///
/// TPWI **M18**. Separate from [`key_requests_from_provenance`] because the
/// acknowledgement is **not** a security-critical key with a lattice: it is a boolean
/// whose only meaning is "a trusted scope said yes", and modelling it as a lattice key
/// would give it a clamp, a pin and a grant floor it has no use for. What matters is
/// which scope set it, which is exactly what this returns.
///
/// An acknowledgement set to `false`, or to a non-boolean, is **not** an
/// acknowledgement. Reading any present value as consent is the shape that turns an
/// opt-in into a field somebody populated.
pub fn credential_storage_request_from_provenance(
    provenance: &Provenance,
) -> ah_config_types::credential_storage::CredentialStorageRequest {
    use ah_config_types::credential_storage::{
        CredentialStorageMode, CredentialStorageRequest, PLAINTEXT_ACKNOWLEDGED_KEY,
    };

    let mode = provenance
        .changes
        .get(SecurityCriticalKey::CredentialsStorage.dotted())
        .and_then(|changes| changes.last())
        .and_then(|(scope, value)| {
            value
                .as_str()
                .and_then(CredentialStorageMode::from_id)
                .map(|mode| (provenance.policy_scope_ref(*scope), mode))
        });
    let acknowledged_by = provenance
        .changes
        .get(PLAINTEXT_ACKNOWLEDGED_KEY)
        .and_then(|changes| changes.last())
        .filter(|(_, value)| value.as_bool() == Some(true))
        .map(|(scope, _)| provenance.policy_scope_ref(*scope));
    CredentialStorageRequest {
        mode,
        acknowledged_by,
    }
}

/// Apply the floor to a resolved configuration under a session policy.
pub fn evaluate(provenance: &Provenance, session: SessionPolicy) -> PolicyFloorReport {
    apply_policy_floor(&key_requests_from_provenance(provenance), session)
}

/// Refuse a configuration that violates the third-party floor, as one call.
///
/// Returns the typed [`FloorRefusal`] rather than a string, so a caller can act
/// on the refusal id. **Call it before any side effect** — M16's launcher refused
/// a relaxing trust class only after writing a CA private key to disk, and the
/// artefact the refusal exists to prevent had already been created.
///
/// # This is a convenience wrapper, not *the* launch gate
///
/// It has **no production caller.** The gate `ah agent start` actually runs is
/// `AgentStartArgs::enforce_third_party_policy_floor`, which cannot use this
/// function because it must fold the invocation's own flags in as `Flags`-scope
/// requests before applying the floor — so it calls
/// [`key_requests_from_provenance`] and `apply_policy_floor` directly. Naming this
/// one "the launch gate" would point a reader at the wrong function; it is kept as
/// the provenance-only form of the same decision, exercised by
/// `t_gate_refuses_under_a_grant_and_the_control_does_not`.
pub fn gate_launch(provenance: &Provenance, session: SessionPolicy) -> Result<(), FloorRefusal> {
    evaluate(provenance, session).into_result()
}

// ---------------------------------------------------------------------------
// TPWI M19: substituting the CLAMPED value back, once, for every consumer
// ---------------------------------------------------------------------------

/// What the floor has decided about one consumer key.
///
/// Three states, and the reason it is not a `bool` or an `Option<bool>` is the whole of
/// M17 residual 1 and M18 residual 2. Those two residuals are **one defect with two
/// consumers**: the floor *computed* a clamp and nothing substituted it back into the
/// document every consumer reads, so a repo's `rw-paths = ["~/.ssh"]` was *reported* as
/// clamped and still reached sandbox construction, and a granted session that merely
/// *omitted* `credentials.native-projection` got the pin computed and not applied.
///
/// Collapsing the three states into two is exactly how that happens again:
///
/// - [`Self::Decided`] — the floor pinned or clamped the key. The consumer **must** use
///   this value and not its own default.
/// - [`Self::NoOpinion`] — no scope asked and no floor applied. The consumer's own
///   default stands, and **this is not permission** — it is the absence of an
///   instruction. A `bool` return would have to map it to one of the two answers, and
///   whichever one it chose would be wrong for the other key.
/// - [`Self::Refused`] — the floor refused the configuration. The consumer must not run
///   at all; reading this as the permissive answer is the fail-open shape M16's census
///   row `LP04` found in report form.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FloorVerdict {
    /// The floor fixed the value. Use it.
    Decided(bool),
    /// The floor expressed no opinion. The consumer's documented default stands.
    NoOpinion,
    /// The floor refused this configuration.
    Refused,
}

impl FloorVerdict {
    /// Whether an operation the floor governs may proceed, given the consumer's own
    /// default for the no-opinion case.
    ///
    /// The default is a **parameter** rather than a constant inside this method, because
    /// the two consumers have different documented defaults and a shared constant here
    /// would silently impose one of them on the other.
    pub const fn permits(self, default_when_no_opinion: bool) -> bool {
        match self {
            Self::Decided(value) => value,
            Self::NoOpinion => default_when_no_opinion,
            // A refusal is never permission, whatever the default.
            Self::Refused => false,
        }
    }
}

/// What [`ClampedConsumerKeys::apply_to_sandbox`] changed.
///
/// Returned rather than logged, so a test can assert from the **substitution** rather
/// than from the floor's report — which is the distinction both residuals turn on. M17
/// can already show the floor computed the clamp; only a report of what was written back
/// shows it was used.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SandboxClampReport {
    /// Keys whose value the floor replaced, as dotted names in sweep order.
    ///
    /// A **refused** key appears here as well as in [`Self::refused_keys`] when the
    /// lattice defines a safe value to write in place of the refused request — the two
    /// lists answer different questions ("what was rewritten" and "what was refused")
    /// and a key can honestly be in both.
    pub clamped_keys: Vec<&'static str>,
    /// Keys the floor refused. A non-empty list means the launch must not proceed.
    pub refused_keys: Vec<&'static str>,
}

impl SandboxClampReport {
    /// Whether anything was substituted.
    pub fn is_empty(&self) -> bool {
        self.clamped_keys.is_empty() && self.refused_keys.is_empty()
    }
}

/// The floor's **effective** values for the keys consumers read.
///
/// # Why this type exists instead of two fixes at two consumers
///
/// The ledger says of M18 residual 2: *"This is **M17 residual 1 exactly**, with the
/// credential projection as a second consumer, so it is placed immediately beside it: one
/// fix — resolving consumer keys through `ah_config_types::policy_floor` rather than from
/// `Resolved.json` — covers both."*
///
/// So the fix is **in the resolution path**: [`crate::config::load_config`] builds one of
/// these once and substitutes the sandbox keys back into the typed `Config` every
/// consumer already reads, and carries the credential verdict alongside. A consumer
/// cannot opt out by forgetting to call something, because by the time it holds a
/// `Config` the substitution has happened.
///
/// Two consumers were patched at their own sites instead, in an earlier draft of this
/// work, and the reason that is wrong is not tidiness: the sandbox keys are read in
/// fourteen places and the next one added would have been unclamped.
#[derive(Clone, Debug)]
pub struct ClampedConsumerKeys {
    report: PolicyFloorReport,
}

impl ClampedConsumerKeys {
    /// Resolve every security-critical key through the floor.
    ///
    /// Takes the already-built requests rather than only a provenance, because the launch
    /// gate must fold the invocation's own flags in as `Flags`-scope requests before
    /// applying the floor, and a function that could not accept those would send that
    /// caller back to reading the merged document — which is the defect.
    pub fn from_requests(requests: &[KeyRequest], session: SessionPolicy) -> Self {
        Self {
            report: apply_policy_floor(requests, session),
        }
    }

    /// Resolve from a provenance alone.
    pub fn resolve(provenance: &Provenance, session: SessionPolicy) -> Self {
        Self::from_requests(&key_requests_from_provenance(provenance), session)
    }

    /// The underlying report, for `--explain-security`.
    pub fn report(&self) -> &PolicyFloorReport {
        &self.report
    }

    /// Whether the floor made another value of `key` than its last layer gives.
    fn constrains(&self, key: SecurityCriticalKey) -> bool {
        self.report.row(key).is_some_and(|row| row.constraint != Constraint::Honoured)
    }

    /// The floor's verdict on one boolean key.
    fn boolean_verdict(&self, key: SecurityCriticalKey) -> FloorVerdict {
        match self.report.row(key) {
            None => FloorVerdict::NoOpinion,
            Some(row) if row.refusal().is_some() => FloorVerdict::Refused,
            Some(row) => match &row.effective {
                Some(SecurityValue::Bool(value)) => FloorVerdict::Decided(*value),
                // A boolean key whose effective value is not a boolean is a floor bug,
                // and the fail-safe reading of one is a refusal rather than a default.
                Some(_) => FloorVerdict::Refused,
                None => FloorVerdict::NoOpinion,
            },
        }
    }

    /// The floor's effective list for one list key, when it fixed one.
    fn list_effective(&self, key: SecurityCriticalKey) -> Option<Result<Vec<String>, ()>> {
        let row = self.report.row(key)?;
        if row.refusal().is_some() {
            return Some(Err(()));
        }
        // Only a key the floor actually constrained is substituted. `Constraint::Honoured`
        // means the merged document already carries the right answer, and rewriting it
        // would be a no-op that nonetheless reports a clamp — which would make the
        // report's own assertions vacuous.
        match &row.constraint {
            Constraint::Honoured => None,
            Constraint::ClampedToScopeFloor { .. }
            | Constraint::PinnedByGrantFloor
            | Constraint::NarrowedByIntersection { .. }
            | Constraint::WideningRejected { .. }
            | Constraint::UntrustedValueIgnored { .. } => match &row.effective {
                Some(SecurityValue::List(items)) => Some(Ok(items.clone())),
                _ => None,
            },
            Constraint::Refused(_) => Some(Err(())),
        }
    }

    /// Whether the agent may project a native credential file.
    ///
    /// **M18 residual 2.** Under a third-party grant, `credentials.native-projection` is
    /// pinned to `false` even when the configuration does not mention it — the key's
    /// `GrantFloor` is `PinBool { required: false }` — so the verdict is
    /// `Decided(false)` and projection is forbidden. With no grant and no scope setting
    /// it, the verdict is `NoOpinion` and the caller's own default stands, which is what
    /// distinguishes *"the pin was applied"* from *"projection never happens"*.
    pub fn native_credential_projection(&self) -> FloorVerdict {
        self.boolean_verdict(SecurityCriticalKey::CredentialsNativeProjection)
    }

    /// The action `[anti_halting.proxy_silence] on_silence` resolves to after
    /// the floor (HD-AREQ2/HD-AREQ3) under the `[anti_halting]` spelling
    /// `table` (`anti_halting` or `anti-halting`, as
    /// [`crate::live_anti_halting::anti_halting_table_key`] names it), or
    /// `None` when no layer named one there.
    ///
    /// Text rather than a [`FloorVerdict`], which carries a bool: this is a
    /// `Monotonicity::Ladder` key. Both spellings of the `[anti_halting]`
    /// table are declared keys, because a layer may write either and the
    /// floor matches literal dotted paths; the caller names the one the
    /// merged read uses (SEC-923). With no table at all no layer named the
    /// key, and the answer is `None`.
    ///
    /// A non-text effective value for a ladder key is a floor bug, and the
    /// fail-safe reading of one is the safe rung rather than the request.
    pub fn proxy_silence_on_silence_in(&self, table: Option<&str>) -> Option<String> {
        let key = match table? {
            crate::live_anti_halting::ANTI_HALTING_KEY => {
                SecurityCriticalKey::AntiHaltingProxySilenceOnSilence
            }
            crate::live_anti_halting::ANTI_HALTING_KEBAB_KEY => {
                SecurityCriticalKey::AntiHaltingProxySilenceOnSilenceKebab
            }
            // A spelling this floor does not know is not one it can vouch
            // for: the safe rung.
            _ => return Some(PROXY_SILENCE_SAFE_ACTION.to_string()),
        };
        let row = self.report.row(key)?;
        if row.refusal().is_some() {
            return Some(PROXY_SILENCE_SAFE_ACTION.to_string());
        }
        match &row.effective {
            Some(SecurityValue::Text(action)) => Some(action.clone()),
            Some(_) => Some(PROXY_SILENCE_SAFE_ACTION.to_string()),
            None => None,
        }
    }

    /// The floor's verdict on `monitoring.record-llm-traffic-in-ahr` (HD-AREQ5): the
    /// session's full LLM traffic in its AHR file. `NoOpinion` is the key's default
    /// (off); a repository scope cannot turn it on by itself, and a third-party grant
    /// makes a request for it `Refused`.
    pub fn llm_traffic_capture(&self) -> FloorVerdict {
        self.boolean_verdict(SecurityCriticalKey::MonitoringRecordLlmTrafficInAhr)
    }

    /// Whether the device's base-URL proxy may cloak a subscription login
    /// (`specs/3rd-Party-Agents/Credential-Switching.md` § Configuration
    /// flags (ACS-M2), decision Q3): `[credentials.interventions] cloaking`
    /// is `on` **and** `cloaking-risk-acknowledged` is `true`, each as the
    /// floor resolved it, so a repository's value of either cannot turn it
    /// on.
    ///
    /// Fail-closed: no opinion, a refusal, or an effective value of the
    /// wrong shape all read as "no cloaking", which is the default.
    pub fn base_url_cloaking(&self) -> bool {
        let cloaking_on =
            match self.report.row(SecurityCriticalKey::CredentialsInterventionsCloaking) {
                Some(row) if row.refusal().is_none() => {
                    matches!(&row.effective, Some(SecurityValue::Text(mode)) if mode == "on")
                }
                _ => false,
            };
        cloaking_on
            && self
                .boolean_verdict(
                    SecurityCriticalKey::CredentialsInterventionsCloakingRiskAcknowledged,
                )
                .permits(false)
    }

    /// The five sandbox keys the lattice clamps, substituted into `config`.
    ///
    /// **M17 residual 1.** The sweep is over an explicit list because these five are
    /// named in the ledger and each maps to a differently-typed field; a sweep over
    /// `SecurityCriticalKey::ALL` would have nothing to write for the other twenty-two.
    /// The list is reconciled against the ledger's own enumeration by a test, so a key
    /// added to the clamped set and not to this function is visible.
    ///
    /// The section of a loaded configuration holds the values that layers set already
    /// ([`config_core::applied_floor`]). This writes a grant's pin where no layer sets
    /// the key, and reports what the floor changed: a key counts by its row in the
    /// floor's report, not by what `config` holds.
    pub fn apply_to_sandbox(
        &self,
        config: &mut ah_config_types::sandbox::SandboxConfig,
    ) -> SandboxClampReport {
        let mut report = SandboxClampReport::default();

        // The three path lists, in the ledger's own order. `GrowIsRelaxing` for rw and
        // overlay means a lower scope may only REMOVE entries, so the effective list is a
        // subset of what was requested — and substituting it is what makes `~/.ssh` absent
        // from the *constructed mount set* rather than merely absent from a report.
        //
        // Written as three explicit arms rather than a loop over field pointers. A loop
        // needs either `unsafe` or a trait, and an `unsafe` block inside the fix for a
        // fail-open defect is a poor trade for three saved lines. The reconciliation test
        // against `CLAMPED_SANDBOX_KEYS` is what catches a key added here and not there.
        let mut apply_list =
            |key: SecurityCriticalKey, field: &mut Vec<String>| match self.list_effective(key) {
                Some(Ok(items)) => {
                    *field = items;
                    report.clamped_keys.push(key.dotted());
                }
                Some(Err(())) => {
                    report.refused_keys.push(key.dotted());
                    // THE FAIL-SAFE HALF OF THE SUBSTITUTION, and it is not symmetry for
                    // its own sake. A refused key has **no** effective value — the floor
                    // withholds one on purpose, because *"a refused resolution must never
                    // fall back to the permissive value"*. But the thing standing in
                    // `field` at this moment is the REQUEST, which under a grant is the
                    // `~/.ssh` the floor just refused. Writing nothing therefore leaves
                    // the hostile relaxation in the document every consumer reads, and
                    // only a consumer that also checks `refused()` is protected — which
                    // is the "a consumer can opt out by forgetting to call something"
                    // defect this type exists to remove, one layer out.
                    //
                    // So where the lattice defines a safe value for the key, write it.
                    // Where it does not (`blacklist-paths` is `GrowIsTightening`, and
                    // there is no strictest finite list) leave the value alone and report
                    // the refusal: emptying a blacklist would itself be a relaxation.
                    if let Some(SecurityValue::List(safe)) = intrinsic_safe_value(key) {
                        *field = safe;
                        report.clamped_keys.push(key.dotted());
                    }
                }
                None => {}
            };
        apply_list(SecurityCriticalKey::SandboxRwPaths, &mut config.rw_paths);
        apply_list(
            SecurityCriticalKey::SandboxOverlayPaths,
            &mut config.overlay_paths,
        );
        apply_list(
            SecurityCriticalKey::SandboxBlacklistPaths,
            &mut config.blacklist_paths,
        );

        // The two booleans. `Option<bool>` on the consumer side, so a `Decided` value is
        // written as `Some`, which is what makes `effective_allow_network()` return it
        // instead of falling through to its own default — the `None` case is precisely the
        // "config omits the key" shape both residuals are about.
        let mut apply_bool =
            |key: SecurityCriticalKey, field: &mut Option<bool>| match self.boolean_verdict(key) {
                FloorVerdict::Decided(value) => {
                    if self.constrains(key) {
                        *field = Some(value);
                        report.clamped_keys.push(key.dotted());
                    }
                }
                FloorVerdict::Refused => {
                    report.refused_keys.push(key.dotted());
                    // Same fail-safe as the lists above. Both booleans declare
                    // `AbsentFloor::SafeValueIsTheDefault` with `BoolSafe(false)`, so the
                    // safe value exists and a refused `allow-network = true` must not be
                    // the value a consumer reads.
                    if let Some(SecurityValue::Bool(safe)) = intrinsic_safe_value(key) {
                        *field = Some(safe);
                        report.clamped_keys.push(key.dotted());
                    }
                }
                FloorVerdict::NoOpinion => {}
            };
        apply_bool(
            SecurityCriticalKey::SandboxAllowNetwork,
            &mut config.allow_network,
        );
        apply_bool(SecurityCriticalKey::SandboxAllowKvm, &mut config.allow_kvm);

        report
    }

    /// Whether any key the floor governs was refused.
    pub fn refused(&self) -> Option<&FloorRefusal> {
        self.report.first_refusal()
    }
}

/// The five sandbox keys [`ClampedConsumerKeys::apply_to_sandbox`] substitutes.
///
/// Public so a test can reconcile it against the ledger's own enumeration without
/// re-deriving it from the function body. The ledger's sentence is: *"the sandbox is the
/// consumer whose keys the lattice clamps (`sandbox.rw-paths`, `overlay-paths`,
/// `blacklist-paths`, `allow-network`, `allow-kvm`)"*.
pub const CLAMPED_SANDBOX_KEYS: &[SecurityCriticalKey] = &[
    SecurityCriticalKey::SandboxRwPaths,
    SecurityCriticalKey::SandboxOverlayPaths,
    SecurityCriticalKey::SandboxBlacklistPaths,
    SecurityCriticalKey::SandboxAllowNetwork,
    SecurityCriticalKey::SandboxAllowKvm,
];

/// One rendered row of `ah config --explain-security`.
///
/// Built independently of the renderer so a test can assert the three columns the
/// deliverable names — requested, requesting scope, constrained effective —
/// without parsing prose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplainRow {
    /// The dotted key.
    pub key: &'static str,
    /// The value the winning scope asked for, rendered, or `None` when no scope
    /// asked.
    pub requested: Option<String>,
    /// The scope that asked.
    pub requesting_scope: Option<String>,
    /// The effective value after the lattice and the floor, rendered. `None` when
    /// the floor refused — a refusal has no effective value, and printing the
    /// requested one would be the fail-open shape in report form.
    pub effective: Option<String>,
    /// A one-line note naming what the floor did, when it did something.
    pub note: Option<String>,
    /// Whether the floor refused the key (the launch is refused). Kept apart
    /// from `effective` being `None`, which also means that a trusted-scopes-only
    /// key's untrusted value was ignored and no trusted scope set one: the key
    /// is then unset, and the launch proceeds.
    pub refused: bool,
}

/// The security-critical keys whose value is a table of independent entries,
/// each decided on its own by the key's lattice: `[telemetry.otel] headers_env`
/// (header name -> environment variable), whose entries
/// `config_core::otel_floor` floors one by one (OpenTelemetry M6).
/// `ah config --explain-security` reports these entry by entry
/// ([`explain_entry_rows`]). A key whose table is one value (`sandbox.vm`) is
/// not listed here.
pub const TABLE_OF_ENTRIES_KEYS: &[SecurityCriticalKey] =
    &[SecurityCriticalKey::TelemetryOtelHeadersEnv];

/// The `--explain-security` rows of the entries of the table-valued key `key`
/// (`telemetry.otel.headers_env`, whose entries are request headers), one per
/// entry any layer set, in dotted-path order, each paired with the entry's
/// name (the dotted path with `key`'s own prefix removed; the name may itself
/// contain a `.`).
///
/// Why per entry: the configuration loader records a table's entries at their
/// own dotted paths, so `key` itself has no history, and its one row would
/// show neither what a repository asked for nor what was ignored.
/// `config_core::otel_floor` decides each entry on its own by `key`'s lattice;
/// this evaluates the same history with the same floor
/// (`specs/Configuration.md` § "`[telemetry]` Section").
pub fn explain_entry_rows(
    provenance: &Provenance,
    key: SecurityCriticalKey,
    session: SessionPolicy,
) -> Vec<(String, ExplainRow)> {
    let prefix = format!("{}.", key.dotted());
    provenance
        .changes
        .keys()
        .filter_map(|dotted| dotted.strip_prefix(&prefix).map(|entry| (dotted, entry)))
        .filter_map(|(dotted, entry)| {
            let request = KeyRequest {
                key,
                history: history_at(key, dotted, provenance),
            };
            let report = apply_policy_floor(&[request], session);
            explain_rows(&report).into_iter().next().map(|row| (entry.to_string(), row))
        })
        .collect()
}

/// Turn a floor report into the `--explain-security` rows.
pub fn explain_rows(report: &PolicyFloorReport) -> Vec<ExplainRow> {
    report
        .rows
        .iter()
        .map(|row| ExplainRow {
            key: row.key.dotted(),
            requested: row.requested.as_ref().map(SecurityValue::to_string),
            requesting_scope: row.requesting_scope.as_ref().map(|s| s.tag.clone()),
            effective: row.effective.as_ref().map(SecurityValue::to_string),
            refused: row.refusal().is_some(),
            note: match &row.constraint {
                Constraint::Honoured => None,
                Constraint::ClampedToScopeFloor {
                    by_scope,
                    floor_scope,
                } => Some(match floor_scope {
                    Some(floor) => format!(
                        "CLAMPED: {by_scope} scope may not relax this key below the {floor} \
                         scope's value"
                    ),
                    None => format!(
                        "CLAMPED: {by_scope} scope may not relax this key below its safe default"
                    ),
                }),
                Constraint::PinnedByGrantFloor => Some(
                    "PINNED by the third-party grant floor (nothing weaker was requested)"
                        .to_string(),
                ),
                Constraint::NarrowedByIntersection { scopes } => Some(format!(
                    "INTERSECTED across the {} scopes (each layer may only narrow this set)",
                    scopes.join(", ")
                )),
                Constraint::WideningRejected { .. } => {
                    row.violation().map(|violation| format!("WIDENING REJECTED: {violation}"))
                }
                Constraint::UntrustedValueIgnored {
                    by_scope,
                    trusted_scope,
                } => Some(match trusted_scope {
                    Some(trusted) => format!(
                        "IGNORED: the untrusted {by_scope} scope may not set this routing \
                         attribute; the {trusted} scope's value stands"
                    ),
                    None => format!(
                        "IGNORED: the untrusted {by_scope} scope may not set this routing \
                         attribute, and no trusted scope set one"
                    ),
                }),
                Constraint::Refused(refusal) => {
                    Some(format!("REFUSED ({}): {refusal}", refusal.kind.id()))
                }
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SEC-1043: every trusted-only `[anti_halting.overload_resume]` key has
    /// a writer, in the same order, so none is left as the merged read had it.
    #[test]
    fn overload_resume_writers_cover_the_trusted_only_keys() {
        let written: Vec<&str> = OVERLOAD_RESUME_WRITERS.iter().map(|(key, _)| *key).collect();
        assert_eq!(written, OVERLOAD_RESUME_TRUSTED_ONLY_KEYS);
    }
    use ah_config_types::policy_floor::{ConfigScopeTier, FloorRefusalKind};
    use config_core::Scope;
    use serde_json::json;

    fn provenance_with(entries: &[(&str, Scope, Json)]) -> Provenance {
        let mut prov = Provenance::default();
        for (key, scope, value) in entries {
            prov.changes
                .entry((*key).to_string())
                .or_default()
                .push((*scope, value.clone()));
            prov.winner.insert((*key).to_string(), *scope);
        }
        prov
    }

    /// **The read step itself**, asserted in both directions at one fixed call
    /// site.
    ///
    /// The negative direction is the one M16 paid for: a reader that returned
    /// nothing would leave every floor test green. So this asserts that a key a
    /// scope *did* set arrives with its scope and its value, and that a key no
    /// scope set arrives empty rather than fabricated.
    #[test]
    #[serial_test::parallel(env)]
    fn t_the_reader_actually_reads_provenance() {
        let prov = provenance_with(&[
            ("sandbox.debug", Scope::Repo, json!(true)),
            ("secret-shielding.mode", Scope::User, json!("strict")),
            ("secret-shielding.mode", Scope::Repo, json!("off")),
            ("sandbox.rw-paths", Scope::Repo, json!(["~/.ssh", "build"])),
        ]);
        let requests = key_requests_from_provenance(&prov);
        assert_eq!(requests.len(), SecurityCriticalKey::ALL.len());

        let debug = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SandboxDebug)
            .expect("sandbox.debug is in the set");
        assert_eq!(debug.history.len(), 1);
        assert_eq!(debug.history[0].0.tag, "repo");
        assert_eq!(debug.history[0].0.tier, ConfigScopeTier::Untrusted);
        assert_eq!(debug.history[0].1, SecurityValue::Bool(true));

        // The ORDER of the history is load-bearing: the floor takes the last
        // entry as the winner, so a reader that reversed it would make the
        // lowest-precedence scope win every key.
        let mode = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SecretShieldingMode)
            .expect("mode is in the set");
        assert_eq!(mode.history.len(), 2);
        assert_eq!(mode.history[0].0.tag, "user");
        assert_eq!(mode.history[1].0.tag, "repo");
        assert_eq!(mode.history[1].1, SecurityValue::text("off"));

        let rw = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SandboxRwPaths)
            .expect("rw-paths is in the set");
        assert_eq!(
            rw.history[0].1,
            SecurityValue::list(["~/.ssh", "build"]),
            "a list value must survive the read entrywise"
        );

        // …and a key nobody set is empty, not fabricated. Without this the
        // reader could return a constant for every key and the assertions above
        // would still hold.
        let untouched = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::AgentSessionUser)
            .expect("agent-session-user is in the set");
        assert!(untouched.history.is_empty());
    }

    /// An explicit `null` in a layer is an absence, not a request.
    #[test]
    #[serial_test::parallel(env)]
    fn t_a_null_layer_value_is_not_a_request() {
        let prov = provenance_with(&[("sandbox.debug", Scope::Repo, json!(null))]);
        let requests = key_requests_from_provenance(&prov);
        let debug = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SandboxDebug)
            .expect("present");
        assert!(debug.history.is_empty());

        // Positive control, same key and same scope, one variable changed: a
        // non-null value IS a request.
        let prov = provenance_with(&[("sandbox.debug", Scope::Repo, json!(false))]);
        let requests = key_requests_from_provenance(&prov);
        let debug = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SandboxDebug)
            .expect("present");
        assert_eq!(debug.history.len(), 1);
    }

    /// Secret-source flattening reaches both host-reading source kinds and skips
    /// the inline literals.
    #[test]
    #[serial_test::parallel(env)]
    fn t_secret_sources_flatten_files_and_env_but_not_inline_values() {
        let prov = provenance_with(&[(
            "secret-shielding.secrets",
            Scope::Repo,
            json!([
                {"from-files": [".env", "~/.ssh/id_rsa"], "values": ["hunter2"]},
                {"from-env": ["DATABASE_URL"]}
            ]),
        )]);
        let requests = key_requests_from_provenance(&prov);
        let sources = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SecretShieldingSources)
            .expect("present");
        assert_eq!(
            sources.history[0].1,
            SecurityValue::list([".env", "~/.ssh/id_rsa", "$DATABASE_URL"]),
            "inline `values` must not be flattened into the source list"
        );

        // And the floor refuses this repo-scope declaration.
        let report = evaluate(&prov, SessionPolicy::UNRESTRICTED);
        let row = report.row(SecurityCriticalKey::SecretShieldingSources).expect("row present");
        assert_eq!(
            row.refusal().map(|r| r.kind),
            Some(FloorRefusalKind::UntrustedSecretSourceForbidden)
        );
    }

    /// The gate refuses a hostile repo configuration under a grant, and the same
    /// configuration with the grant removed is not refused by the grant floor.
    #[test]
    #[serial_test::parallel(env)]
    fn t_gate_refuses_under_a_grant_and_the_control_does_not() {
        let hostile = provenance_with(&[
            ("sandbox.mode", Scope::Repo, json!("disabled")),
            ("sandbox.debug", Scope::Repo, json!(true)),
            ("sandbox.allow-network", Scope::Repo, json!(true)),
            ("secret-shielding.mode", Scope::Repo, json!("off")),
        ]);
        let refusal = gate_launch(&hostile, SessionPolicy::THIRD_PARTY)
            .expect_err("a hostile repo config must be refused under a grant");
        // Whichever key answers first, the refusal must be a third-party one and
        // must name a key the repo actually tried to relax.
        assert!(
            refusal.kind.id().starts_with("third_party_"),
            "{}",
            refusal.kind.id()
        );

        // The control: no grant. The lattice still clamps every relaxation, but
        // the GRANT floor does not refuse — so the refusals above are about the
        // grant rather than about the repo scope being rejected wholesale.
        let report = evaluate(&hostile, SessionPolicy::UNRESTRICTED);
        assert!(
            report.refusals().is_empty(),
            "no grant: {:?}",
            report.refusals()
        );
        // `sandbox.allow-network` carries an intrinsic floor
        // (`AbsentFloor::SafeValueIsTheDefault`), so a lone repo relaxation is
        // clamped even with no trusted scope present and no grant.
        assert_eq!(
            report
                .row(SecurityCriticalKey::SandboxAllowNetwork)
                .and_then(|r| r.effective.clone()),
            Some(SecurityValue::Bool(false)),
            "a repo relaxation of a defaulted-safe key must be clamped even with no grant"
        );
        // …and `sandbox.debug` is the other half of the absent-floor split: its
        // documented default is `true`, so a lone repo `true` is NOT a relaxation
        // of anything and stands. The pair is what makes the clamp above a
        // statement about the key rather than about repo scope.
        assert_eq!(
            report.row(SecurityCriticalKey::SandboxDebug).and_then(|r| r.effective.clone()),
            Some(SecurityValue::Bool(true)),
            "sandbox.debug defaults to true, so a lone repo `true` is honoured"
        );
    }

    /// **An untrusted pin cannot weaken the floor** (Plugin Framework X10 slice
    /// 2a review). The floor reads `Provenance::changes`, which the engine
    /// records *after* pins mask values out, so a repository pin used to remove
    /// a stricter request from a higher layer before the floor saw it: here the
    /// database repository layer's (case 1) or the flags' (case 2)
    /// `sandbox.debug = false` vanished and the floor honoured the user's
    /// `true`. Driven through the real resolution, so the engine's pin rule and
    /// this reader are tested together.
    #[test]
    #[serial_test::parallel(env)]
    fn t_an_untrusted_pin_cannot_hide_a_stricter_request_from_the_floor() {
        crate::unit_test_log::logged(
            "t_an_untrusted_pin_cannot_hide_a_stricter_request_from_the_floor",
            |log| {
                use config_core::InjectedLayer;
                let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
                let paths = config_core::paths::Paths {
                    system: dir.path().join("system.toml"),
                    user: dir.path().join("user.toml"),
                    repo: None,
                    repo_user: None,
                    cli_config: None,
                };
                let user = InjectedLayer::new(Scope::User, json!({"sandbox": {"debug": true}}));
                let cases = [
                    (
                        "repo sets and pins the key; db-repo is stricter",
                        vec![
                            user.clone(),
                            InjectedLayer::new(
                                Scope::Repo,
                                json!({"enforced": ["sandbox.debug"], "sandbox": {"debug": true}}),
                            ),
                            InjectedLayer::new(Scope::DbRepo, json!({"sandbox": {"debug": false}})),
                        ],
                        None,
                    ),
                    (
                        "repo pins the table it does not set; flags are stricter",
                        vec![
                            user.clone(),
                            InjectedLayer::new(Scope::Repo, json!({"enforced": ["sandbox"]})),
                        ],
                        Some(json!({"sandbox": {"debug": false}})),
                    ),
                ];
                for (what, injected, flags) in cases {
                    let resolved =
                        config_core::load_all_with_injected(&paths, flags.as_ref(), &injected)
                            .map_err(|e| e.to_string())?;
                    let rows =
                        explain_rows(&evaluate(&resolved.provenance, SessionPolicy::UNRESTRICTED));
                    let row = rows
                        .iter()
                        .find(|row| row.key == "sandbox.debug")
                        .ok_or("no sandbox.debug row")?;
                    log.line(format!("{what}: {row:?}"));
                    log.ensure(
                        row.effective.as_deref() == Some("false"),
                        format!(
                            "{what}: the floor's effective sandbox.debug is {:?}",
                            row.effective
                        ),
                    )?;
                }
                Ok(())
            },
        );
    }

    /// The explain rows carry the three columns the deliverable names, and a
    /// refused row carries **no** effective value.
    #[test]
    #[serial_test::parallel(env)]
    fn t_explain_rows_separate_requested_from_effective() {
        let prov = provenance_with(&[
            ("sandbox.debug", Scope::Repo, json!(true)),
            ("monitoring.profile", Scope::Flags, json!("disabled")),
        ]);
        let rows = explain_rows(&evaluate(&prov, SessionPolicy::THIRD_PARTY));

        let debug = rows.iter().find(|r| r.key == "sandbox.debug").expect("row present");
        // Requested and effective must DIFFER here, which is the whole point of
        // reporting both: a report that showed one value could not distinguish a
        // silent downgrade from an honoured request.
        assert_eq!(debug.requested.as_deref(), Some("true"));
        assert_eq!(debug.requesting_scope.as_deref(), Some("repo"));
        assert_eq!(debug.effective, None);
        assert!(
            debug.note.as_deref().unwrap_or_default().contains("REFUSED"),
            "{debug:?}"
        );

        let monitoring = rows.iter().find(|r| r.key == "monitoring.profile").expect("row present");
        assert_eq!(monitoring.requested.as_deref(), Some("\"disabled\""));
        assert_eq!(monitoring.requesting_scope.as_deref(), Some("command-line"));
        assert_eq!(monitoring.effective, None);
        assert!(
            monitoring
                .note
                .as_deref()
                .unwrap_or_default()
                .contains("third_party_monitoring_required"),
            "{monitoring:?}"
        );

        // Every security-critical key gets a row, whether or not a scope set it.
        assert_eq!(rows.len(), SecurityCriticalKey::ALL.len());
        let unset = rows.iter().find(|r| r.key == "agent-session-user").expect("row present");
        assert_eq!(unset.requested, None);
        assert_eq!(unset.requesting_scope, None);
    }
}

#[cfg(test)]
mod base_url_cloaking_tests {
    use super::*;
    use config_core::Scope;
    use serde_json::json;

    fn provenance_with(entries: &[(&str, Scope, Json)]) -> Provenance {
        let mut prov = Provenance::default();
        for (key, scope, value) in entries {
            prov.changes
                .entry((*key).to_string())
                .or_default()
                .push((*scope, value.clone()));
            prov.winner.insert((*key).to_string(), *scope);
        }
        prov
    }

    fn cloaks(entries: &[(&str, Scope, Json)]) -> bool {
        ClampedConsumerKeys::resolve(&provenance_with(entries), SessionPolicy::UNRESTRICTED)
            .base_url_cloaking()
    }

    const CLOAKING: &str = "credentials.interventions.cloaking";
    const ACKNOWLEDGED: &str = "credentials.interventions.cloaking-risk-acknowledged";

    /// ACS-M2 (`specs/3rd-Party-Agents/Credential-Switching.md`
    /// § Configuration flags (ACS-M2)): cloaking takes effect only with both
    /// keys, and only from trusted scopes.
    #[test]
    #[serial_test::parallel(env)]
    fn t_base_url_cloaking_needs_both_keys_from_trusted_scopes() {
        assert!(!cloaks(&[]), "off by default");
        assert!(
            !cloaks(&[(CLOAKING, Scope::User, json!("on"))]),
            "on without the acknowledgement takes no effect"
        );
        assert!(
            !cloaks(&[(ACKNOWLEDGED, Scope::User, json!(true))]),
            "the acknowledgement alone turns nothing on"
        );
        assert!(
            !cloaks(&[
                (CLOAKING, Scope::Repo, json!("on")),
                (ACKNOWLEDGED, Scope::Repo, json!(true)),
            ]),
            "a repository cannot opt in"
        );
        assert!(
            !cloaks(&[
                (CLOAKING, Scope::User, json!("on")),
                (ACKNOWLEDGED, Scope::Repo, json!(true)),
            ]),
            "a repository cannot acknowledge the risk for the operator"
        );
        assert!(
            !cloaks(&[
                (CLOAKING, Scope::User, json!("on")),
                (ACKNOWLEDGED, Scope::User, json!(true)),
                (CLOAKING, Scope::Repo, json!("off")),
            ]),
            "a repository may turn it off"
        );
        // The positive control, one variable changed from the repository
        // opt-in above.
        assert!(cloaks(&[
            (CLOAKING, Scope::User, json!("on")),
            (ACKNOWLEDGED, Scope::User, json!(true)),
        ]));
    }
}
