// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a profile's `sudo` and `sandbox.sudo` come from
//! (`specs/Execution-Profiles.md` § "The origin of sudo settings").
//!
//! Settings that arm the sudo broker count only with a known origin. A
//! published revision records the layers they came from, as a pin of its
//! document; a contract records the origin of every field.

use std::collections::BTreeMap;

use ah_config_types::branch::visible;
use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_config_types::sudo::SudoConfig;
use ah_rest_api_contract::{DiagnosticCode, FieldDiagnostic, FieldOrigin};

use crate::contract::ResolvedExecutionContract;
use crate::revision::RevisionDocument;

/// The two fields that arm the broker.
pub const SUDO_FIELDS: [&str; 2] = ["sudo", "sandbox.sudo"];

/// The layers whose settings a published revision may carry: the ones that
/// outlive a process and that no workspace or repository writes.
const PUBLISHING_LAYERS: [&str; 6] = ["built-in", "system", "managed", "user", "db-org", "db-team"];

/// The tier tag of an untrusted layer (`ConfigScopeTier::Untrusted.id()`).
const UNTRUSTED_TIER: &str = "untrusted";

/// The scope tags of the layers each field came from.
pub type SudoOrigins = BTreeMap<String, Vec<String>>;

/// What the origins of a field say about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Judgement {
    /// A layer that may set it, directly or through a revision that says so, or
    /// admission accepted it.
    Proven,
    /// The launch states it: it counts if whoever asks may state it.
    Stated,
    /// Its parent's contract has it.
    Parent,
    /// Nothing says where it came from.
    Unproven,
}

/// The settings a launch of `body` runs with: `sandbox.sudo`, then `sudo` over
/// it, key by key, as the launch folds them.
pub fn effective(body: &ExecutionProfileBody) -> SudoConfig {
    let mut settings = body
        .sandbox
        .as_ref()
        .and_then(|sandbox| sandbox.sudo.clone())
        .unwrap_or_default();
    if let Some(sudo) = &body.sudo {
        settings.merge(sudo);
    }
    settings
}

/// The settings of `body`, field by field.
fn settings(body: &ExecutionProfileBody) -> [(&'static str, Option<&SudoConfig>); 2] {
    let embedded = body.sandbox.as_ref().and_then(|sandbox| sandbox.sudo.as_ref());
    [
        (SUDO_FIELDS[0], body.sudo.as_ref()),
        (SUDO_FIELDS[1], embedded),
    ]
}

/// Whether `body` states any sudo setting, also one that allows nothing by itself:
/// beside a profile that allows commands it changes what they run as.
pub fn states_settings(body: &ExecutionProfileBody) -> bool {
    settings(body)
        .iter()
        .any(|(_, sudo)| sudo.is_some_and(|sudo| *sudo != SudoConfig::default()))
}

/// The fields whose origin counts for a launch of `body`: none when it does not
/// arm the broker, else every one that is set, because each decides a part of
/// what runs (the account, for example).
pub fn fields_to_judge(body: &ExecutionProfileBody) -> Vec<&'static str> {
    if !effective(body).is_armed() {
        return Vec::new();
    }
    settings(body)
        .into_iter()
        .filter(|(_, sudo)| sudo.is_some_and(|sudo| *sudo != SudoConfig::default()))
        .map(|(field, _)| field)
        .collect()
}

/// Whether `document` records that its `field` came from layers that may set it.
fn is_recorded(document: &RevisionDocument, field: &str) -> bool {
    document
        .pins
        .sudo_origins
        .as_ref()
        .and_then(|origins| origins.get(field))
        .is_some_and(|layers| {
            !layers.is_empty()
                && layers.iter().all(|layer| PUBLISHING_LAYERS.contains(&layer.as_str()))
        })
}

/// Judge `field` by its origins; `revision` is the published revision the
/// contract pins. A field without an origin is unproven.
pub fn judge(
    field: &str,
    origins: &BTreeMap<String, Vec<FieldOrigin>>,
    revision: Option<&RevisionDocument>,
) -> Judgement {
    // Contracts stored before `sandbox.sudo` had an origin of its own record
    // that of its table.
    let origins = origins
        .get(field)
        .or_else(|| (field == SUDO_FIELDS[1]).then(|| origins.get("sandbox")).flatten())
        .map(Vec::as_slice)
        .unwrap_or_default();
    if origins.contains(&FieldOrigin::Accepted) {
        return Judgement::Proven;
    }
    origins
        .iter()
        .map(|origin| match origin {
            FieldOrigin::Layer { scope, tier, .. }
                if tier != UNTRUSTED_TIER && PUBLISHING_LAYERS.contains(&scope.as_str()) =>
            {
                Judgement::Proven
            }
            FieldOrigin::Revision { .. }
                if revision.is_some_and(|document| is_recorded(document, field)) =>
            {
                Judgement::Proven
            }
            FieldOrigin::Override | FieldOrigin::Inline { .. } => Judgement::Stated,
            FieldOrigin::Accepted => Judgement::Proven,
            FieldOrigin::Parent => Judgement::Parent,
            FieldOrigin::Layer { .. }
            | FieldOrigin::Revision { .. }
            | FieldOrigin::Binding { .. }
            | FieldOrigin::Default => Judgement::Unproven,
        })
        .max()
        .unwrap_or(Judgement::Unproven)
}

/// The refusal of a field of unproven origin. It says no value.
pub fn unproven(
    field: &str,
    profile: Option<&str>,
    revision: Option<&str>,
    origins: Vec<FieldOrigin>,
) -> FieldDiagnostic {
    let profile = profile.map(visible);
    let message = match (revision, profile) {
        (Some(revision), profile) => format!(
            "revision {} of profile {} allows sudo commands, and it does not record where that \
             setting came from; publish the profile again, then move its bindings to the new \
             revision",
            visible(revision),
            profile.unwrap_or_default()
        ),
        (None, Some(profile)) => format!(
            "profile {profile} allows sudo commands, and nothing shows that the setting came \
             from user, team, organization or system configuration; set it there, then start \
             it again"
        ),
        (None, None) => "the launch allows sudo commands, and nothing records who allowed \
                         them; start it again"
            .to_string(),
    };
    FieldDiagnostic::error(field, DiagnosticCode::UntrustedLayer, message, origins)
}

/// The refusals of the fields of `contract` whose origin is unproven; `document`
/// is the published revision it pins. Whether whoever asks may state the others
/// is admission's to say.
pub fn refusals(
    contract: &ResolvedExecutionContract,
    document: Option<&RevisionDocument>,
) -> Vec<FieldDiagnostic> {
    let origins = contract.origins();
    fields_to_judge(&contract.body())
        .into_iter()
        .filter(|field| judge(field, &origins, document) == Judgement::Unproven)
        .map(|field| {
            unproven(
                field,
                contract.profile.as_deref(),
                contract.profile_revision.as_deref(),
                origins.get(field).cloned().unwrap_or_default(),
            )
        })
        .collect()
}

/// Whether `document` alone would arm the broker with a field whose origin it
/// does not record.
pub fn needs_publishing_again(document: &RevisionDocument) -> bool {
    effective(&document.fields).is_armed()
        && settings(&document.fields)
            .iter()
            .any(|(field, sudo)| sudo.is_some() && !is_recorded(document, field))
}

/// The origins a revision of `contract` records: `None` when it does not arm
/// the broker, so that its id is the one it always had.
///
/// Refused when a field came from anything but a layer that may set it.
pub fn origins_to_record(
    contract: &ResolvedExecutionContract,
    body: &ExecutionProfileBody,
) -> Result<Option<SudoOrigins>, Vec<FieldDiagnostic>> {
    let settings = settings(body);
    if !effective(body).is_armed() {
        return Ok(None);
    }
    let mut all = contract.origins();
    let (mut recorded, mut errors) = (SudoOrigins::new(), Vec::new());
    for (field, _) in settings.into_iter().filter(|(_, sudo)| sudo.is_some()) {
        let judged = judge(field, &all, None);
        let origins = all.remove(field).unwrap_or_default();
        if judged != Judgement::Proven {
            errors.push(FieldDiagnostic::error(
                field,
                DiagnosticCode::UntrustedLayer,
                "a published revision takes sudo settings only from user, team, organization \
                 and system configuration",
                origins,
            ));
            continue;
        }
        let mut layers: Vec<String> = origins
            .iter()
            .filter_map(|origin| match origin {
                FieldOrigin::Layer { scope, .. } => Some(scope.clone()),
                _ => None,
            })
            .collect();
        layers.sort();
        layers.dedup();
        recorded.insert(field.to_string(), layers);
    }
    if errors.is_empty() {
        Ok(Some(recorded))
    } else {
        Err(errors)
    }
}
