// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Explicit user consent** for a secret-shielding source that leaves the
//! workspace (TPWI **M20**, M17 residual 5).
//!
//! # The gap this closes
//!
//! `specs/Configuration.md` §"Trust-tiered secret-shielding sources" states the
//! requirement in one sentence with two halves: *"**Absolute / `~` /
//! parent-traversal / `from-env` / wide-glob sources** require **user, org, or
//! system** scope **plus explicit user consent** (the same consent needed to
//! broaden a third-party grant's secret-source set)."*
//!
//! M17 landed the **scope** half — `ah_config_types::policy_floor` refuses those
//! shapes from `repo`/`repo-user` in *every* session, grant or not, because a
//! hostile repository does not need a grant to point the shielding loader at
//! `~/.ssh/id_rsa`. It did not land the **consent** half: a user-scope
//! `from-files = ["~/.ssh/id_rsa"]` was accepted with no prompt, and every value
//! it loads becomes a shielding token in the relay's memory.
//!
//! # Why this is wiring and not design
//!
//! The machinery is [`ah_local_db::hook_consent::HookConsentStore`], keyed by
//! `(hook_key, sha256(command_text), introducing_scope)` — exactly the shape the
//! `[branch]` lifecycle hooks use in [`crate::rest_branch_cmd`]. No migration and
//! no new table: the `hook_key` is the dotted security-critical key
//! (`secret-shielding.secrets`) and the `command_text` is **the source text as
//! written**, so a changed declaration hashes differently and is not consented.
//!
//! # The division of labour with the policy floor, and why it is not a gap
//!
//! This module only ever asks about a source from a **trusted** scope. An
//! escaping source from `repo`/`repo-user` is not a consent question at all: the
//! floor refuses it outright and consent cannot relax a floor — the same
//! structure as `resolve_branch_hook`, which asserts the grant refusal *before*
//! it opens the consent store. The launch gate that performs that refusal is
//! `AgentStartArgs::enforce_third_party_policy_floor`, called unconditionally
//! (`crates/ah-cli/src/agent/start.rs:4741`), reached through
//! [`crate::security_floor::key_requests_from_provenance`].
//!
//! # A missing consent drops the SOURCE, it does not refuse the SESSION
//!
//! Chosen deliberately, and the spec does not decide it. Its conformance clause
//! enumerates four obligations and every one of them is about something else:
//! *"a repo-scope `from-files = ["~/.ssh/id_rsa", "../secrets", "**/*.pem"]` MUST
//! be rejected; a workspace-relative repo-scope source that is a **symlink** out
//! of the workspace (including one swapped in after validation) MUST be rejected
//! at open time; an over-cap file MUST be rejected; and the provenance audit field
//! MUST record the introducing scope for each accepted source."* The first is the
//! untrusted case the floor already owns and the next two are the loader's; none
//! says what a **trusted-but-unconsented** source does. Three reasons for
//! dropping it:
//!
//! 1. **It is strictly safer than refusing.** The failure mode of refusing is an
//!    operator who removes the shielding declaration to get a session to start,
//!    which loses the shielding for *every* source — the security control
//!    disabling itself under load.
//! 2. **It matches the loader's existing semantics.** `load_known_values`
//!    documents that *"declaring a source that is absent in a given environment
//!    is not an error"*. An unconsented source is absent for this session.
//! 3. **Dropping is observable.** The source is reported, so "it silently did
//!    nothing" is not a possible outcome; see [`SecretSourceDecision`].
//!
//! The shielding **mode** is untouched, so a `strict` session still fails closed
//! on a body it cannot fully scan — dropping a source narrows what is *known*,
//! never what is *enforced*.

use std::collections::HashMap;
use std::io::{IsTerminal, Write};

use ah_config_types::policy_floor::{
    ConfigScopeTier, PathSourceClass, SecurityCriticalKey, SecurityValue, classify_path_source,
};
use ah_config_types::secret_shielding::SecretShieldingConfig;
use ah_local_db::hook_consent::HookConsentStore;
use config_core::provenance::Provenance;
use llm_api_proxy::secret_shielding::SecretSourceContext;

/// The non-interactive consent override, mirroring
/// `AH_BRANCH_TRUST_REPO_HOOKS`.
///
/// Its own named constant rather than an inline string literal for the reason the
/// branch-hook one has one: the spelling appears in a refusal message, in this
/// module, and in a test, and three copies of a security escape hatch's name is
/// three chances for one of them to be wrong in the permissive direction.
pub const AH_TRUST_SECRET_SOURCES: &str = "AH_TRUST_SECRET_SOURCES";

/// The `hook_key` column value every secret-source consent record carries.
///
/// The dotted security-critical key, so the consent namespace cannot drift from
/// the key the policy floor and `ah config --explain-security` name.
pub const fn secret_source_consent_hook_key() -> &'static str {
    SecurityCriticalKey::SecretShieldingSources.dotted()
}

/// Whether consent for one source is required, already recorded, or absent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceConsent {
    /// The declared shape stays inside the workspace, so consent gates nothing.
    ///
    /// **This is not "consent was granted".** It is the absence of a question —
    /// the distinction that keeps this module from being "refuses every source",
    /// and the one the ledger's positive control asserts.
    NotRequired,
    /// Consent for **this exact source text**, from this introducing scope, is
    /// recorded.
    Granted,
    /// Consent is required and is not recorded. The source is dropped.
    Missing,
    /// The source escapes the workspace **and** was introduced by an untrusted
    /// scope. Not a consent question: the policy floor refuses it and consent
    /// cannot relax a floor. Reported separately so a reader is sent to the floor
    /// rather than to the consent store.
    ForbiddenByFloor,
}

impl SourceConsent {
    /// Whether this verdict allows the source to reach the loader.
    pub const fn permits_loading(self) -> bool {
        match self {
            Self::NotRequired | Self::Granted => true,
            Self::Missing | Self::ForbiddenByFloor => false,
        }
    }

    /// Whether **this module** removes the source from the resolved
    /// configuration.
    ///
    /// Only [`Self::Missing`], and the asymmetry with [`Self::permits_loading`] is
    /// deliberate rather than an oversight: a
    /// [`Self::ForbiddenByFloor`] source must not load either, but the thing that
    /// stops it is the floor's **refusal of the whole launch**
    /// (`AgentStartArgs::enforce_third_party_policy_floor`, which reaches
    /// `FloorRefusalKind::UntrustedSecretSourceForbidden`), not a quiet filter
    /// here. Filtering it here as well would convert a launch refusal into a
    /// session that starts with one fewer source — strictly *weaker*, because the
    /// operator would never learn their repository tried it.
    ///
    /// The residual that leaves: the **direct launchers** (`ah codex`,
    /// `ah claude`) reach [`crate::agent_launchers::resolve_effective_secret_shielding`]
    /// without running that launch gate, so on that path an untrusted escaping
    /// source is reported here and refused nowhere. Closing it means adding the
    /// floor gate to the direct-launcher path, which is a change to the launch
    /// sequence rather than to the consent model, and is not attempted here.
    pub const fn removed_by_consent_gate(self) -> bool {
        matches!(self, Self::Missing)
    }

    /// The stable, greppable id used in diagnostics and tests.
    pub const fn id(self) -> &'static str {
        match self {
            Self::NotRequired => "secret_source_consent_not_required",
            Self::Granted => "secret_source_consent_granted",
            Self::Missing => "secret_source_consent_missing",
            Self::ForbiddenByFloor => "secret_source_forbidden_by_floor",
        }
    }
}

/// One declared secret source, with the scope that introduced it and the shape
/// class the configuration engine assigned to its text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeclaredSecretSource {
    /// The source **as written**: a `from-files` entry verbatim, or a `from-env`
    /// name rendered `$NAME` (the rendering
    /// [`crate::security_floor`] already applies before the floor classifies it).
    /// This exact string is the consent store's `command_text`.
    pub text: String,
    /// The scope tag (`user`, `system`, `db-org`, `repo`, …), matching
    /// `Scope::policy_tag`. This exact string is the consent store's
    /// `introducing_scope`.
    pub scope_tag: String,
    /// The trust tier of that scope.
    pub scope_tier: ConfigScopeTier,
    /// The shape class of [`Self::text`].
    pub class: PathSourceClass,
}

impl DeclaredSecretSource {
    /// Whether this source's **shape** needs consent.
    ///
    /// Defined as the negation of
    /// [`PathSourceClass::permitted_from_untrusted_scope`] rather than as its own
    /// list of classes: the spec's two clauses enumerate the *same* five shapes
    /// ("absolute / `~` / parent-traversal / `from-env` / wide-glob"), so a second
    /// list here would be the drifting-second-list defect, and a class added to
    /// the enum would be consent-exempt by omission.
    pub fn consent_required(&self) -> bool {
        !self.class.permitted_from_untrusted_scope()
    }

    /// The env var name when [`Self::text`] is the `$NAME` rendering of a
    /// `from-env` entry.
    pub fn env_var_name(&self) -> Option<&str> {
        self.text.strip_prefix('$')
    }
}

/// What was decided about one declared source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SecretSourceDecision {
    /// The source.
    pub source: DeclaredSecretSource,
    /// The verdict.
    pub consent: SourceConsent,
}

/// Enumerate the declared secret sources, each with the scope that introduced it.
///
/// Reads [`crate::security_floor::key_requests_from_provenance`] — the public
/// function that already turns `config-core`'s provenance into the floor's
/// `(scope, value)` histories, and the one place `from-files` and `from-env` are
/// flattened into source texts. Going through it rather than re-walking
/// `provenance.changes` is deliberate: a second flattening could disagree with
/// the floor about what the declared sources *are*, and the floor's answer is the
/// one that decides refusals.
///
/// # Attribution when several scopes declare the same source
///
/// The `secrets` list is **accumulated** across layers, so one text can appear in
/// more than one scope's history. The attribution taken here is the **least
/// trusted** declaring scope, which is the fail-safe direction: it can only move
/// a source from "no question asked" towards "refused by the floor", never the
/// other way. Taking the history's first entry instead would attribute to the
/// *lowest-precedence* scope, and precedence runs the other way from trust here
/// (`user` is lower-precedence and more trusted than `repo`).
pub fn declared_secret_sources(provenance: &Provenance) -> Vec<DeclaredSecretSource> {
    let requests = crate::security_floor::key_requests_from_provenance(provenance);
    let Some(request) = requests
        .iter()
        .find(|request| request.key == SecurityCriticalKey::SecretShieldingSources)
    else {
        return Vec::new();
    };

    // Insertion-ordered: the diagnostics and the tests both read better when the
    // sources come out in declaration order rather than hash order.
    let mut order: Vec<String> = Vec::new();
    let mut attributed: HashMap<String, (String, ConfigScopeTier)> = HashMap::new();
    for (scope, value) in &request.history {
        let SecurityValue::List(texts) = value else {
            continue;
        };
        for text in texts {
            match attributed.get(text) {
                Some((_, held)) if tier_rank(*held) <= tier_rank(scope.tier) => {}
                Some(_) => {
                    attributed.insert(text.clone(), (scope.tag.clone(), scope.tier));
                }
                None => {
                    order.push(text.clone());
                    attributed.insert(text.clone(), (scope.tag.clone(), scope.tier));
                }
            }
        }
    }

    order
        .into_iter()
        .filter_map(|text| {
            let (scope_tag, scope_tier) = attributed.remove(&text)?;
            Some(DeclaredSecretSource {
                class: classify_path_source(&text),
                text,
                scope_tag,
                scope_tier,
            })
        })
        .collect()
}

/// Trust rank, lowest first, derived from [`ConfigScopeTier::ALL`] (*"Every tier,
/// weakest first"*) so a tier added to the enum does not need an edit here and
/// cannot silently rank as most-trusted.
fn tier_rank(tier: ConfigScopeTier) -> usize {
    ConfigScopeTier::ALL.iter().position(|t| *t == tier).unwrap_or(usize::MAX)
}

/// The **read-only** consent state of one source: what is already recorded, with
/// no prompt, no env override and no write.
///
/// Separate from [`obtain_consent`] because the two have different side effects
/// and only one of them belongs in a report. `ah config --explain-security`-style
/// surfaces and tests want this one.
pub async fn recorded_consent(
    store: &HookConsentStore<'_>,
    source: &DeclaredSecretSource,
) -> anyhow::Result<SourceConsent> {
    if !source.consent_required() {
        return Ok(SourceConsent::NotRequired);
    }
    if source.scope_tier == ConfigScopeTier::Untrusted {
        return Ok(SourceConsent::ForbiddenByFloor);
    }
    let consented = store
        .is_consented(
            secret_source_consent_hook_key(),
            &source.text,
            &source.scope_tag,
        )
        .await?;
    Ok(if consented {
        SourceConsent::Granted
    } else {
        SourceConsent::Missing
    })
}

/// As [`recorded_consent`], then — for a source that is not yet consented — the
/// env override or an interactive prompt, persisting a granted consent.
///
/// The order is the one `resolve_branch_hook` uses, for the same reasons:
/// previously-recorded consent first so an identical declaration is not
/// re-prompted; then [`AH_TRUST_SECRET_SOURCES`] as the non-interactive override;
/// then a y/N prompt **only** on a TTY; and with neither of those, no consent —
/// which here drops the source rather than aborting.
pub async fn obtain_consent(
    store: &HookConsentStore<'_>,
    source: &DeclaredSecretSource,
) -> anyhow::Result<SourceConsent> {
    match recorded_consent(store, source).await? {
        SourceConsent::NotRequired => return Ok(SourceConsent::NotRequired),
        SourceConsent::Granted => return Ok(SourceConsent::Granted),
        SourceConsent::ForbiddenByFloor => return Ok(SourceConsent::ForbiddenByFloor),
        SourceConsent::Missing => {}
    }

    let granted = if env_consent_granted() {
        true
    } else if std::io::stdin().is_terminal() {
        prompt_source_consent(source).unwrap_or(false)
    } else {
        false
    };
    if !granted {
        return Ok(SourceConsent::Missing);
    }

    // Persisted keyed by the source-text hash + introducing scope, so a CHANGED
    // declaration hashes differently and is not consented.
    store
        .record_consent(
            secret_source_consent_hook_key(),
            &source.text,
            &source.scope_tag,
        )
        .await?;
    tracing::warn!(
        target: "ah::shield::consent",
        source = %source.text,
        scope = %source.scope_tag,
        class = %source.class,
        "consented to a secret-shielding source outside the workspace (persisted)"
    );
    Ok(SourceConsent::Granted)
}

/// Whether the non-interactive consent override is set.
fn env_consent_granted() -> bool {
    std::env::var(AH_TRUST_SECRET_SOURCES)
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Interactive y/N consent prompt, reached only on a TTY.
fn prompt_source_consent(source: &DeclaredSecretSource) -> std::io::Result<bool> {
    let mut err = std::io::stderr();
    writeln!(err)?;
    writeln!(
        err,
        "A secret-shielding source introduced by {} scope reads host material from outside the \
         workspace ({}):",
        source.scope_tag, source.class
    )?;
    writeln!(err, "    {}", source.text)?;
    write!(
        err,
        "Its contents will be loaded into the proxy's memory for this session. Allow it? [y/N] "
    )?;
    err.flush()?;
    let mut response = String::new();
    std::io::stdin().read_line(&mut response)?;
    Ok(response.trim().eq_ignore_ascii_case("y"))
}

/// Decide every declared source, opening the local consent store once.
///
/// # Why this is synchronous, and why it runs on its own thread
///
/// Its only production caller — `agent_launchers::apply_secret_source_consent`,
/// called from [`crate::agent_launchers::resolve_effective_secret_shielding`] — is a
/// synchronous function reached from two `async fn`s. `Handle::block_on` from
/// inside a runtime panics and `block_in_place` requires a multi-threaded one, so
/// the future is driven on a dedicated thread with its own current-thread
/// runtime: correct from both a sync and an async caller, at the cost of one
/// short-lived thread per launch resolution — and only when there is at least one
/// consent-requiring source to ask about.
///
/// # Fail-safe on a store error
///
/// A consent store that cannot be opened or queried yields
/// [`SourceConsent::Missing`] for every consent-requiring source, never
/// `Granted`. An unavailable database is the absence of evidence that the user
/// consented, and reading it as consent is the fail-open shape.
/// Consent-*exempt* sources are unaffected, so a broken database does not
/// disable shielding.
pub fn decide_secret_sources(sources: Vec<DeclaredSecretSource>) -> Vec<SecretSourceDecision> {
    // Everything decidable without the database, decided here. When nothing needs
    // the database, the database is not opened at all.
    let needs_store = sources
        .iter()
        .any(|source| source.consent_required() && source.scope_tier != ConfigScopeTier::Untrusted);
    if !needs_store {
        return sources.into_iter().map(decide_without_store).collect();
    }

    // The fail-safe answer, computed BEFORE the store is consulted so the error
    // paths below cannot reach for a shorter one. Returning an empty vector on a
    // store failure would be **fail-open**: `drop_unconsented_sources` drops only
    // what a decision names, so no decisions means nothing dropped, which means
    // the unconsented escaping source survives — the exact inversion of what a
    // broken consent store should produce.
    let fallback: Vec<SecretSourceDecision> =
        sources.iter().cloned().map(decide_without_store).collect();

    let worker = std::thread::spawn(move || -> anyhow::Result<Vec<SecretSourceDecision>> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async move {
            let db = ah_local_db::connection::Database::open_daemon_default()
                .await
                .map_err(|error| anyhow::anyhow!("failed to open the consent store: {error}"))?;
            let store = HookConsentStore::new(db.pool());
            let mut decisions = Vec::with_capacity(sources.len());
            for source in sources {
                let consent = obtain_consent(&store, &source).await?;
                decisions.push(SecretSourceDecision { source, consent });
            }
            Ok(decisions)
        })
    });

    match worker.join() {
        Ok(Ok(decisions)) => decisions,
        Ok(Err(error)) => {
            tracing::warn!(
                target: "ah::shield::consent",
                error = %error,
                "secret-source consent could not be resolved; dropping every source that \
                 requires consent"
            );
            fallback
        }
        Err(_) => {
            tracing::warn!(
                target: "ah::shield::consent",
                "the secret-source consent worker panicked; dropping every source that \
                 requires consent"
            );
            fallback
        }
    }
}

/// The verdict for one source that needs no database lookup — and the fail-safe
/// verdict for one that does, when the database is unavailable.
///
/// A consent-requiring source from a trusted scope yields
/// [`SourceConsent::Missing`]: an unavailable consent store is the **absence of
/// evidence** that the user consented, and reading it as consent is the fail-open
/// shape. A consent-exempt source is unaffected, so a broken database narrows
/// what loads rather than disabling shielding.
fn decide_without_store(source: DeclaredSecretSource) -> SecretSourceDecision {
    let consent = if !source.consent_required() {
        SourceConsent::NotRequired
    } else if source.scope_tier == ConfigScopeTier::Untrusted {
        SourceConsent::ForbiddenByFloor
    } else {
        SourceConsent::Missing
    };
    SecretSourceDecision { source, consent }
}

/// Remove every source [`SourceConsent::removed_by_consent_gate`] names from
/// `config`.
///
/// Returns the dropped decisions, so a caller reports rather than guesses. The
/// cut is made on [`SecretShieldingConfig::secrets`] — the *declared source
/// lists* — which is upstream of `secret_shielding_env_exports`, so a dropped
/// source becomes neither an `AH_SHIELD_FROM` nor an `AH_SHIELD_ENV` entry and
/// therefore neither a `--shield-from` nor a `--shield-env` proxy flag.
///
/// `exempt` holds source texts that did not come from the configuration
/// hierarchy at all — the per-invocation `--shield-from` / `--shield-env` flags.
/// Those are the running user's own explicit instruction for this one session,
/// which is what the `[branch]` hooks also treat as trusted without a prompt
/// (*"a flag override … is an explicit, per-invocation instruction from the
/// running user and is TRUSTED"*); typing the flag **is** the consent, and there
/// is no durable declaration for a consent record to be bound to.
pub fn drop_unconsented_sources(
    config: &mut SecretShieldingConfig,
    decisions: &[SecretSourceDecision],
    exempt: &std::collections::HashSet<String>,
) -> Vec<SecretSourceDecision> {
    let mut dropped: Vec<SecretSourceDecision> = Vec::new();
    for decision in decisions {
        if !decision.consent.removed_by_consent_gate() || exempt.contains(&decision.source.text) {
            continue;
        }
        let text = &decision.source.text;
        let env_name = decision.source.env_var_name();
        for group in &mut config.secrets {
            group.from_files.retain(|entry| entry != text);
            if let Some(name) = env_name {
                group.from_env.retain(|entry| entry != name);
            }
        }
        dropped.push(decision.clone());
    }
    config.secrets.retain(|group| !group.is_empty());
    dropped
}

/// Build the host-side [`SecretSourceContext`] the proxy's loader needs: the
/// workspace root for the open-time containment test, and the **provenance audit
/// field** — the introducing scope of every source that survived the consent
/// gate.
///
/// `specs/Configuration.md` §"Trust-tiered secret-shielding sources":
/// *"Every loaded secret source carries a 'which scope introduced this source'
/// audit field so an operator can see whether a source came from a trusted scope
/// or an untrusted workspace."* The field itself lives on
/// [`llm_api_proxy::secret_shielding::KnownValue::introducing_scope`]; this is
/// where the value for it comes from.
///
/// Only *loadable* decisions are attributed, so the map cannot claim a scope for
/// a source that was dropped.
pub fn secret_source_context(
    decisions: &[SecretSourceDecision],
    workspace_root: Option<std::path::PathBuf>,
) -> SecretSourceContext {
    let mut context = SecretSourceContext {
        workspace_root,
        introducing_scopes: HashMap::new(),
    };
    for decision in decisions.iter().filter(|d| d.consent.permits_loading()) {
        context.introducing_scopes.insert(
            decision.source.text.clone(),
            decision.source.scope_tag.clone(),
        );
        // A `from-env` source is declared as a bare name and rendered `$NAME` for
        // the classifier. Record both spellings so the loader finds the
        // attribution whichever one it looks up.
        if let Some(name) = decision.source.env_var_name() {
            context
                .introducing_scopes
                .insert(name.to_string(), decision.source.scope_tag.clone());
        }
    }
    context
}

/// Decide every declared source in `provenance` in one call.
pub fn resolve_secret_source_decisions(provenance: &Provenance) -> Vec<SecretSourceDecision> {
    decide_secret_sources(declared_secret_sources(provenance))
}

#[cfg(test)]
mod tests {
    use super::*;
    use config_core::Scope;
    use serde_json::json;

    fn provenance_with(entries: &[(Scope, serde_json::Value)]) -> Provenance {
        let mut prov = Provenance::default();
        for (scope, value) in entries {
            prov.changes
                .entry(SecurityCriticalKey::SecretShieldingSources.dotted().to_string())
                .or_default()
                .push((*scope, value.clone()));
        }
        prov
    }

    /// The enumeration reads the production flattening in both directions: a
    /// source a scope DID declare arrives with its scope, its text and its class,
    /// and a provenance with no secret sources arrives empty rather than
    /// fabricated.
    #[test]
    #[serial_test::parallel(env)]
    fn t_declared_sources_carry_their_scope_and_class() {
        let prov = provenance_with(&[(
            Scope::User,
            json!([{ "from-files": [".env", "~/.ssh/id_rsa"], "from-env": ["AWS_SECRET_ACCESS_KEY"], "values": ["hunter2"] }]),
        )]);
        let sources = declared_secret_sources(&prov);
        let texts: Vec<&str> = sources.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![".env", "~/.ssh/id_rsa", "$AWS_SECRET_ACCESS_KEY"],
            "inline `values` must not be enumerated as a host-reading source"
        );
        assert!(sources.iter().all(|s| s.scope_tag == "user"));
        assert_eq!(sources[0].class, PathSourceClass::WorkspaceRelative);
        assert!(!sources[0].consent_required());
        assert_eq!(sources[1].class, PathSourceClass::HomeAnchored);
        assert!(sources[1].consent_required());
        // The defect `PathSourceClass::EnvVarReference` closes: before that class
        // existed, `$AWS_SECRET_ACCESS_KEY` classified as workspace-relative and
        // `consent_required()` was FALSE for it.
        assert_eq!(sources[2].class, PathSourceClass::EnvVarReference);
        assert!(sources[2].consent_required());
        assert_eq!(sources[2].env_var_name(), Some("AWS_SECRET_ACCESS_KEY"));

        // The negative direction, which is the one M16's census rows ST12/LP02b
        // survived: a reader that returned a constant would pass everything above.
        assert!(declared_secret_sources(&Provenance::default()).is_empty());
    }

    /// A source declared by two scopes is attributed to the **least trusted** of
    /// them, whichever order the history arrives in.
    #[test]
    #[serial_test::parallel(env)]
    fn t_attribution_takes_the_least_trusted_declaring_scope() {
        let declaration = json!([{ "from-files": ["~/.ssh/id_rsa"] }]);
        for order in [
            vec![
                (Scope::User, declaration.clone()),
                (Scope::Repo, declaration.clone()),
            ],
            vec![
                (Scope::Repo, declaration.clone()),
                (Scope::User, declaration.clone()),
            ],
        ] {
            let sources = declared_secret_sources(&provenance_with(&order));
            assert_eq!(sources.len(), 1, "the text is one source, not two");
            assert_eq!(sources[0].scope_tag, "repo", "{order:?}");
            assert_eq!(sources[0].scope_tier, ConfigScopeTier::Untrusted);
        }

        // POSITIVE CONTROL, one variable changed: with only the trusted scope
        // declaring it, the attribution IS the trusted scope — so the row above
        // is not "always says repo".
        let sources = declared_secret_sources(&provenance_with(&[(Scope::User, declaration)]));
        assert_eq!(sources[0].scope_tag, "user");
        assert_eq!(sources[0].scope_tier, ConfigScopeTier::Configured);
    }

    /// An escaping source from an untrusted scope is the **floor's** verdict, not
    /// a consent question — asserted without a database, because the point is
    /// that the database is never consulted for it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn t_an_untrusted_escaping_source_is_the_floors_verdict() {
        let db = ah_local_db::connection::Database::open_in_memory().await.expect("db");
        let store = HookConsentStore::new(db.pool());

        let repo_source = DeclaredSecretSource {
            text: "~/.ssh/id_rsa".to_string(),
            scope_tag: "repo".to_string(),
            scope_tier: ConfigScopeTier::Untrusted,
            class: PathSourceClass::HomeAnchored,
        };
        assert_eq!(
            recorded_consent(&store, &repo_source).await.unwrap(),
            SourceConsent::ForbiddenByFloor
        );
        // …and recording consent for it does not change the verdict: consent
        // cannot relax a floor.
        store
            .record_consent(secret_source_consent_hook_key(), "~/.ssh/id_rsa", "repo")
            .await
            .unwrap();
        assert_eq!(
            recorded_consent(&store, &repo_source).await.unwrap(),
            SourceConsent::ForbiddenByFloor
        );

        // POSITIVE CONTROL, exactly one variable changed (the tier): the same
        // text from a trusted scope IS a consent question.
        let user_source = DeclaredSecretSource {
            scope_tag: "user".to_string(),
            scope_tier: ConfigScopeTier::Configured,
            ..repo_source.clone()
        };
        assert_eq!(
            recorded_consent(&store, &user_source).await.unwrap(),
            SourceConsent::Missing
        );
    }

    /// `drop_unconsented_sources` cuts the source from the declared lists, counts
    /// what it cut, and leaves a consented sibling in the same group alone.
    #[test]
    #[serial_test::parallel(env)]
    fn t_dropping_cuts_the_source_and_keeps_its_siblings() {
        use ah_config_types::secret_shielding::{SecretShieldMode, SecretSource};

        let mut config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: None,
            secrets: vec![SecretSource {
                from_files: vec![".env".to_string(), "~/.ssh/id_rsa".to_string()],
                from_env: vec!["AWS_SECRET_ACCESS_KEY".to_string()],
                ..Default::default()
            }],
        };
        let decisions = vec![
            SecretSourceDecision {
                source: DeclaredSecretSource {
                    text: ".env".to_string(),
                    scope_tag: "user".to_string(),
                    scope_tier: ConfigScopeTier::Configured,
                    class: PathSourceClass::WorkspaceRelative,
                },
                consent: SourceConsent::NotRequired,
            },
            SecretSourceDecision {
                source: DeclaredSecretSource {
                    text: "~/.ssh/id_rsa".to_string(),
                    scope_tag: "user".to_string(),
                    scope_tier: ConfigScopeTier::Configured,
                    class: PathSourceClass::HomeAnchored,
                },
                consent: SourceConsent::Missing,
            },
            SecretSourceDecision {
                source: DeclaredSecretSource {
                    text: "$AWS_SECRET_ACCESS_KEY".to_string(),
                    scope_tag: "user".to_string(),
                    scope_tier: ConfigScopeTier::Configured,
                    class: PathSourceClass::EnvVarReference,
                },
                consent: SourceConsent::Granted,
            },
        ];

        let dropped = drop_unconsented_sources(&mut config, &decisions, &Default::default());
        // Counted, not read off a verdict.
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].source.text, "~/.ssh/id_rsa");
        assert_eq!(config.secrets[0].from_files, vec![".env".to_string()]);
        // The GRANTED env source survives — the cut is per source, not per group.
        assert_eq!(
            config.secrets[0].from_env,
            vec!["AWS_SECRET_ACCESS_KEY".to_string()]
        );

        // The audit map covers the two loadable sources and NOT the dropped one.
        let context = secret_source_context(&decisions, None);
        assert_eq!(
            context.introducing_scopes.get(".env").map(String::as_str),
            Some("user")
        );
        assert_eq!(
            context.introducing_scopes.get("AWS_SECRET_ACCESS_KEY").map(String::as_str),
            Some("user")
        );
        assert!(!context.introducing_scopes.contains_key("~/.ssh/id_rsa"));
    }

    /// **An unavailable consent store is not consent.**
    ///
    /// The fail-open shape this rules out is specific and was briefly present: on
    /// a store error, returning an empty decision vector. `drop_unconsented_sources`
    /// drops only what a decision *names*, so "no decisions" means "nothing
    /// dropped" means the unconsented escaping source survives — a broken
    /// database granting consent to everything.
    #[test]
    #[serial_test::serial(env)]
    fn t_a_broken_consent_store_yields_missing_not_granted() {
        let _env = crate::test_env::EnvSnapshot::take();
        // A database path that cannot be opened: a file under a path component
        // that is itself a regular file.
        let dir = tempfile::tempdir().expect("tempdir");
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, "x").expect("write blocker");
        let unopenable = blocker.join("daemon.sqlite");
        std::env::set_var("AH_DAEMON_DB_PATH", &unopenable);

        let escaping = DeclaredSecretSource {
            text: "~/.ssh/id_rsa".to_string(),
            scope_tag: "user".to_string(),
            scope_tier: ConfigScopeTier::Configured,
            class: PathSourceClass::HomeAnchored,
        };
        let exempt_shape = DeclaredSecretSource {
            text: "ws.env".to_string(),
            class: PathSourceClass::WorkspaceRelative,
            ..escaping.clone()
        };

        let decisions = decide_secret_sources(vec![escaping, exempt_shape]);
        // Every source still has a decision — the vector is not empty, which is
        // the fail-open shape itself.
        assert_eq!(decisions.len(), 2, "{decisions:?}");
        assert_eq!(decisions[0].consent, SourceConsent::Missing);
        assert!(!decisions[0].consent.permits_loading());
        assert!(decisions[0].consent.removed_by_consent_gate());
        // POSITIVE CONTROL on the same axis: a broken store does not disable
        // shielding for the sources it has no say over.
        assert_eq!(decisions[1].consent, SourceConsent::NotRequired);
        assert!(decisions[1].consent.permits_loading());

        std::env::remove_var("AH_DAEMON_DB_PATH");
    }

    /// The per-invocation `--shield-from` exemption, and its control.
    #[test]
    #[serial_test::parallel(env)]
    fn t_a_cli_declared_source_is_exempt_and_a_config_declared_one_is_not() {
        use ah_config_types::secret_shielding::{SecretShieldMode, SecretSource};

        let decision = SecretSourceDecision {
            source: DeclaredSecretSource {
                text: "~/.ssh/id_rsa".to_string(),
                scope_tag: "user".to_string(),
                scope_tier: ConfigScopeTier::Configured,
                class: PathSourceClass::HomeAnchored,
            },
            consent: SourceConsent::Missing,
        };
        let build = || SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: None,
            secrets: vec![SecretSource {
                from_files: vec!["~/.ssh/id_rsa".to_string()],
                ..Default::default()
            }],
        };

        let mut exempted = build();
        let exempt: std::collections::HashSet<String> =
            ["~/.ssh/id_rsa".to_string()].into_iter().collect();
        assert!(
            drop_unconsented_sources(&mut exempted, std::slice::from_ref(&decision), &exempt)
                .is_empty()
        );
        assert_eq!(
            exempted.secrets[0].from_files,
            vec!["~/.ssh/id_rsa".to_string()]
        );

        // CONTROL: the identical decision with an empty exemption set drops it.
        let mut not_exempted = build();
        assert_eq!(
            drop_unconsented_sources(&mut not_exempted, &[decision], &Default::default()).len(),
            1
        );
        assert!(not_exempted.secrets.is_empty());
    }
}
