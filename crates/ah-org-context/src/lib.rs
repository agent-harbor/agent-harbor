// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure org-context RBAC resolver for `.ah/org/org.toml`
//! ([`specs/Public/Organizational-Context.md`], schema `ah.org-context.v1`).
//!
//! This crate is the **pure, unit-tested foundation** of the org-context
//! authorization model: it parses the authoritative `.ah/org/org.toml` document,
//! matches a signed-in principal to a `[[people]]` entry (by `ah_user_ids` or by
//! chat bindings), and resolves that person's request-category grants — filtered
//! by project scope — into an [`OrgContextAuthority2`] the server can map onto the
//! contract's share / suggestion authority types.
//!
//! It carries **no** server, DB, or async dependencies: everything here is a
//! deterministic function of the parsed document plus the caller-supplied
//! identity. The DB lookups that produce a principal's `sub` and chat bindings
//! live upstream (a later stage); the matchers here are pure over their inputs.
//!
//! # Mint authority (Decision C)
//!
//! [`OrgContext::resolve`] derives a [`WorkspaceRole`] for share-minting:
//!
//! - solo / unrestricted (no `.ah/org/`) ⇒ [`WorkspaceRole::Owner`];
//! - a bound person whose resolved grants include `task.steer` or the `"*"`
//!   wildcard ⇒ [`WorkspaceRole::Operator`];
//! - a bound person **without** `task.steer` ⇒ [`WorkspaceRole::Viewer`];
//! - an unknown / unbound principal ⇒ [`WorkspaceRole::Viewer`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::{OrgContextAuthority, WorkspaceRole};
use ah_rest_api_contract::suggestions::SuggesterAuthority;
use serde::Deserialize;
use serde::de::{Deserializer, Visitor};

/// The only schema version this crate understands.
pub const SCHEMA_V1: &str = "ah.org-context.v1";

/// The wildcard grant token (`"*"`) — a role that carries it holds every request
/// category. It is a resolver concept, not a [`RequestCategory`] value.
const GRANT_WILDCARD: &str = "*";

/// The parsed `.ah/org/org.toml` document (`ah.org-context.v1`).
///
/// Field-for-field with the schema in `Organizational-Context.md`. Parsed through
/// [`parse`] (which enforces the schema version and rejects malformed/ambiguous
/// documents) or produced as the unrestricted solo-developer default via
/// [`solo`].
///
/// **This type deliberately does not implement [`Deserialize`].** The only way to
/// obtain an `OrgContext` from TOML is via [`parse`] (fail-closed, schema-gated)
/// or [`parse_lenient`] (the legacy subset path); a caller cannot
/// `toml::from_str::<OrgContext>` to sidestep the schema gate — the version check
/// runs on a private raw type *before* an `OrgContext` is ever constructed.
#[derive(Debug, Clone)]
pub struct OrgContext {
    /// The schema tag (`ah.org-context.v1`).
    pub schema: String,
    /// The `[org]` metadata block.
    pub org: Option<OrgMeta>,
    /// The `[[roles]]` table — roles and the grants they confer.
    pub roles: Vec<Role>,
    /// The `[[people]]` table — people and the roles they hold.
    pub people: Vec<Person>,
    /// The `[escalation]` block (parsed, not consumed here).
    pub escalation: Option<Escalation>,
    /// The `[spend]` block (parsed, not consumed here).
    pub spend: Option<Spend>,
    /// The solo-developer default: no `.ah/org/` exists, so the workspace
    /// developer implicitly holds every grant. Never deserialized from TOML.
    unrestricted: bool,
}

/// Private raw shape used to deserialize an `org.toml` document *before* the
/// schema gate and structural validation run. Keeping deserialization on this
/// private type — never on the public [`OrgContext`] — is what makes the schema
/// check non-bypassable: there is no public `Deserialize` surface that skips it.
#[derive(Debug, Deserialize)]
struct RawOrgContext {
    /// The declared schema tag, or `None` when the key is absent.
    #[serde(default)]
    schema: Option<String>,
    #[serde(default)]
    org: Option<OrgMeta>,
    #[serde(default)]
    roles: Vec<Role>,
    #[serde(default)]
    people: Vec<Person>,
    #[serde(default)]
    escalation: Option<Escalation>,
    #[serde(default)]
    spend: Option<Spend>,
}

impl OrgContext {
    /// Build the public context from the raw deserialized shape (no validation).
    /// The schema string is preserved verbatim (empty when the key was absent).
    fn from_raw(raw: RawOrgContext) -> OrgContext {
        OrgContext {
            schema: raw.schema.unwrap_or_default(),
            org: raw.org,
            roles: raw.roles,
            people: raw.people,
            escalation: raw.escalation,
            spend: raw.spend,
            unrestricted: false,
        }
    }
}

/// The `[org]` metadata block.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct OrgMeta {
    /// The organization's display name.
    #[serde(default)]
    pub name: Option<String>,
    /// Pointer to the org's mission/constraints spec.
    #[serde(default)]
    pub constraints_spec: Option<String>,
}

/// A role and the request-category grants it confers, optionally scoped to a set
/// of projects.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Role {
    /// Stable role id (e.g. `founder`, `product-owner`, `contributor`).
    pub id: String,
    /// Human-readable description.
    #[serde(default)]
    pub description: Option<String>,
    /// Granted request categories. A single `"*"` entry grants every category.
    #[serde(default)]
    pub grants: Vec<String>,
    /// Project scope: `Some(list)` restricts the grants to those projects;
    /// `None` means the grants apply to every project.
    #[serde(default)]
    pub projects: Option<Vec<String>>,
}

/// A person, the roles they hold, and the external identities that resolve to
/// them.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Person {
    /// Stable person id.
    pub id: String,
    /// Display name.
    #[serde(default)]
    pub name: Option<String>,
    /// The role ids this person holds.
    #[serde(default)]
    pub roles: Vec<String>,
    /// Chat bindings by channel (`telegram`, `slack`, …) to a platform id/handle.
    #[serde(default)]
    pub chat: Option<BTreeMap<String, String>>,
    /// Agent Harbor account uuids that map (primary) to this person.
    #[serde(default)]
    pub ah_user_ids: Option<Vec<String>>,
}

/// The `[escalation]` block: a per-category ordered list of roles to ask, plus a
/// `default` chain. Parsed but not consumed at this stage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Escalation {
    /// Category name → ordered list of roles to ask (first reachable wins).
    pub by_category: BTreeMap<String, Vec<String>>,
    /// The fallback chain used when a category has no specific entry.
    pub default: Vec<String>,
}

impl<'de> Deserialize<'de> for Escalation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // The `[escalation]` table mixes category keys with a reserved `default`
        // key. Deserialize the whole table as a map, then split `default` out —
        // robust across TOML's model (avoids `#[serde(flatten)]` pitfalls).
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::deserialize(deserializer)?;
        let default = map.remove("default").unwrap_or_default();
        Ok(Escalation {
            by_category: map,
            default,
        })
    }
}

/// The `[spend]` block: per-role monthly spend envelopes.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Spend(pub BTreeMap<String, SpendEnvelope>);

/// A single role's spend envelope.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct SpendEnvelope {
    /// The monthly USD envelope: `"unlimited"` or a number.
    pub monthly_usd: MonthlyUsd,
}

/// A monthly spend envelope: either unlimited or a fixed USD amount.
#[derive(Debug, Clone, PartialEq)]
pub enum MonthlyUsd {
    /// `"unlimited"` — no cap.
    Unlimited,
    /// A fixed monthly USD amount.
    Amount(f64),
}

impl<'de> Deserialize<'de> for MonthlyUsd {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct MonthlyUsdVisitor;

        impl Visitor<'_> for MonthlyUsdVisitor {
            type Value = MonthlyUsd;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(r#"a number or the string "unlimited""#)
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<MonthlyUsd, E> {
                if v.eq_ignore_ascii_case("unlimited") {
                    Ok(MonthlyUsd::Unlimited)
                } else {
                    Err(E::custom(format!(
                        r#"expected "unlimited" or a number, got {v:?}"#
                    )))
                }
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<MonthlyUsd, E> {
                Ok(MonthlyUsd::Amount(v))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<MonthlyUsd, E> {
                Ok(MonthlyUsd::Amount(v as f64))
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<MonthlyUsd, E> {
                Ok(MonthlyUsd::Amount(v as f64))
            }
        }

        deserializer.deserialize_any(MonthlyUsdVisitor)
    }
}

/// Errors from parsing or loading an org context.
#[derive(Debug, thiserror::Error)]
pub enum OrgContextError {
    /// The TOML failed to parse into the schema.
    #[error("failed to parse org context: {0}")]
    Parse(#[from] toml::de::Error),
    /// The document declares a `schema` this crate does not support (or omits it
    /// entirely — an empty string here means the `schema` key was absent).
    #[error("unsupported org-context schema {0:?}, expected {SCHEMA_V1:?}")]
    UnsupportedSchema(String),
    /// Two `[[roles]]` (or two `[[people]]`) declared the same id. An ambiguous
    /// document is rejected rather than silently resolving to the first match.
    #[error("duplicate {kind} id {id:?}")]
    DuplicateId {
        /// `"role"` or `"person"`.
        kind: &'static str,
        /// The repeated id.
        id: String,
    },
    /// A person, escalation chain, or spend envelope referenced a role that no
    /// `[[roles]]` entry defines (a dangling reference).
    #[error("{referrer} references undefined role {role:?}")]
    UndefinedRole {
        /// Human-readable description of what held the dangling reference.
        referrer: String,
        /// The undefined role id.
        role: String,
    },
    /// A `grants = [...]` entry was neither `"*"` nor a known request category.
    /// Unknown grant tokens are rejected rather than silently ignored, since a
    /// dropped grant would misrepresent a role's authority.
    #[error("role {role:?} has a malformed grant {grant:?}: not \"*\" or a known request category")]
    MalformedGrant {
        /// The role whose grant list held the bad entry.
        role: String,
        /// The offending grant string.
        grant: String,
    },
    /// An `[escalation]` key was neither `default` nor a known request category.
    #[error("escalation key {key:?} is not \"default\" or a known request category")]
    MalformedEscalationCategory {
        /// The offending escalation key.
        key: String,
    },
    /// Reading the org-context file failed (a read error other than "absent").
    #[error("failed to read org context '{path}': {source}")]
    Io {
        /// The path that failed to read.
        path: PathBuf,
        /// The underlying IO error.
        source: std::io::Error,
    },
}

/// Parse an org context from an `org.toml` document string.
///
/// **Fail-closed.** Loading a document is the only place authority is widened, so
/// this refuses anything it cannot fully account for:
///
/// - the `schema` must be exactly `ah.org-context.v1` (enforced on a private raw
///   type *before* an [`OrgContext`] exists, so it cannot be bypassed);
/// - `[[roles]]` and `[[people]]` ids must be unique ([`OrgContextError::DuplicateId`]);
/// - every role referenced by a person, an escalation chain, or a spend envelope
///   must be defined ([`OrgContextError::UndefinedRole`]);
/// - every grant must be `"*"` or a known request category
///   ([`OrgContextError::MalformedGrant`]);
/// - every escalation key must be `default` or a known request category
///   ([`OrgContextError::MalformedEscalationCategory`]);
/// - a `[spend]` `monthly_usd` must be a number or `"unlimited"` (a malformed
///   value is rejected while deserializing the raw document).
pub fn parse(toml_str: &str) -> Result<OrgContext, OrgContextError> {
    let raw: RawOrgContext = toml::from_str(toml_str)?;
    validate(raw)
}

/// Parse an org context **without** enforcing the schema version or the
/// structural fail-closed checks — the legacy subset path the Extras Marketplace
/// publish gate has always used for schema-less `org.toml` documents.
///
/// This is not an authority-mint path; use [`parse`] for anything that decides
/// share / suggestion authority. It exists solely so the compatibility wrapper in
/// `ah-extras` keeps accepting the subset documents it always has, now that
/// [`OrgContext`] no longer exposes a `Deserialize` bypass.
pub fn parse_lenient(toml_str: &str) -> Result<OrgContext, OrgContextError> {
    let raw: RawOrgContext = toml::from_str(toml_str)?;
    Ok(OrgContext::from_raw(raw))
}

/// Enforce the schema gate and every structural fail-closed rule, then construct
/// the validated [`OrgContext`].
fn validate(raw: RawOrgContext) -> Result<OrgContext, OrgContextError> {
    // 1. Non-bypassable schema gate: an absent key surfaces as an empty string.
    match raw.schema.as_deref() {
        Some(SCHEMA_V1) => {}
        Some(other) => return Err(OrgContextError::UnsupportedSchema(other.to_string())),
        None => return Err(OrgContextError::UnsupportedSchema(String::new())),
    }

    // 2. Roles: reject duplicate ids and malformed grants.
    let mut role_ids: BTreeSet<String> = BTreeSet::new();
    for role in &raw.roles {
        if !role_ids.insert(role.id.clone()) {
            return Err(OrgContextError::DuplicateId {
                kind: "role",
                id: role.id.clone(),
            });
        }
        for grant in &role.grants {
            if grant != GRANT_WILDCARD && RequestCategory::parse(grant).is_none() {
                return Err(OrgContextError::MalformedGrant {
                    role: role.id.clone(),
                    grant: grant.clone(),
                });
            }
        }
    }

    // 3. People: reject duplicate ids and dangling role references.
    let mut person_ids: BTreeSet<String> = BTreeSet::new();
    for person in &raw.people {
        if !person_ids.insert(person.id.clone()) {
            return Err(OrgContextError::DuplicateId {
                kind: "person",
                id: person.id.clone(),
            });
        }
        for role in &person.roles {
            if !role_ids.contains(role) {
                return Err(OrgContextError::UndefinedRole {
                    referrer: format!("person {:?}", person.id),
                    role: role.clone(),
                });
            }
        }
    }

    // 4. Escalation: keys must be a known category (`default` is already split
    //    out by `Escalation`'s deserializer); every chain role must be defined.
    if let Some(esc) = &raw.escalation {
        for (key, chain) in &esc.by_category {
            if RequestCategory::parse(key).is_none() {
                return Err(OrgContextError::MalformedEscalationCategory { key: key.clone() });
            }
            for role in chain {
                if !role_ids.contains(role) {
                    return Err(OrgContextError::UndefinedRole {
                        referrer: format!("escalation chain {key:?}"),
                        role: role.clone(),
                    });
                }
            }
        }
        for role in &esc.default {
            if !role_ids.contains(role) {
                return Err(OrgContextError::UndefinedRole {
                    referrer: "escalation default chain".to_string(),
                    role: role.clone(),
                });
            }
        }
    }

    // 5. Spend: every envelope's role must be defined. (A malformed `monthly_usd`
    //    value is already rejected while deserializing the raw document.)
    if let Some(spend) = &raw.spend {
        for role in spend.0.keys() {
            if !role_ids.contains(role) {
                return Err(OrgContextError::UndefinedRole {
                    referrer: "spend envelope".to_string(),
                    role: role.clone(),
                });
            }
        }
    }

    Ok(OrgContext::from_raw(raw))
}

/// Load the org context for a workspace: read `<root>/.ah/org/org.toml`.
///
/// Returns `Ok(None)` when the file is absent (the solo-developer default — the
/// caller substitutes [`solo`]); parses and schema-checks otherwise.
pub fn load_for_workspace(root: &Path) -> Result<Option<OrgContext>, OrgContextError> {
    let path = root.join(".ah/org/org.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(parse(&text)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(OrgContextError::Io { path, source }),
    }
}

/// The unrestricted **solo-developer** context: every grant is held. Used when a
/// workspace has no `.ah/org/` directory.
pub fn solo() -> OrgContext {
    OrgContext {
        schema: SCHEMA_V1.to_string(),
        org: None,
        roles: Vec::new(),
        people: Vec::new(),
        escalation: None,
        spend: None,
        unrestricted: true,
    }
}

impl OrgContext {
    /// Whether this is the unrestricted solo-developer context (holds every
    /// grant).
    pub fn is_unrestricted(&self) -> bool {
        self.unrestricted
    }

    /// Resolve a person's authority for a project.
    ///
    /// The union of each of the person's roles' grants, filtered by project
    /// scope: a role with `projects = Some(list)` contributes only when
    /// `project` is in `list`; a role with no `projects` applies everywhere. A
    /// `"*"` grant means the person holds every category. An unknown / unbound
    /// `person_id` resolves to a viewer with no grants.
    pub fn resolve(&self, person_id: &str, project: Option<&str>) -> OrgContextAuthority2 {
        if self.unrestricted {
            return OrgContextAuthority2::unrestricted();
        }

        let Some(person) = self.people.iter().find(|p| p.id == person_id) else {
            // Unknown / unbound principal: authenticated (we were handed a sub to
            // resolve) but not a bound person, so no request category is granted.
            return OrgContextAuthority2 {
                workspace_role: WorkspaceRole::Viewer,
                authenticated: true,
                bound_identity: false,
                grants: BTreeSet::new(),
                wildcard: false,
            };
        };

        let mut grants = BTreeSet::new();
        let mut wildcard = false;
        for role in &self.roles {
            if !person.roles.iter().any(|r| r == &role.id) {
                continue;
            }
            let in_scope = match &role.projects {
                None => true,
                Some(scoped) => match project {
                    Some(p) => scoped.iter().any(|s| s == p),
                    // A project-scoped role contributes nothing without a project
                    // context to match against.
                    None => false,
                },
            };
            if !in_scope {
                continue;
            }
            for grant in &role.grants {
                if grant == GRANT_WILDCARD {
                    wildcard = true;
                } else if let Some(cat) = RequestCategory::parse(grant) {
                    grants.insert(cat);
                }
                // Unknown grant tokens are ignored (forward-compatible).
            }
        }

        let workspace_role = derive_workspace_role(wildcard, &grants);
        OrgContextAuthority2 {
            workspace_role,
            authenticated: true,
            bound_identity: true,
            grants,
            wildcard,
        }
    }

    /// The first person whose `ah_user_ids` contains `ah_user_id` (the primary
    /// identity match).
    pub fn person_for_account(&self, ah_user_id: &str) -> Option<&str> {
        self.people
            .iter()
            .find(|p| {
                p.ah_user_ids.as_ref().is_some_and(|ids| ids.iter().any(|id| id == ah_user_id))
            })
            .map(|p| p.id.as_str())
    }

    /// The ordered role ids of the `[escalation]` chain for `category`.
    ///
    /// Returns the category's explicit chain when one is configured, otherwise
    /// the `[escalation].default` fallback chain, and an empty vec when neither
    /// is configured (no `[escalation]` block at all, or the unrestricted
    /// solo-developer context — there is no one to escalate to).
    ///
    /// # Security contract
    ///
    /// The lookup is keyed on the typed [`RequestCategory`] the request is
    /// scoped to and reads only validated configuration. Nothing a client sends
    /// (a header, message content, or any request-supplied string) can reach
    /// this method or influence which chain is returned.
    pub fn escalation_chain(&self, category: RequestCategory) -> Vec<String> {
        let Some(esc) = &self.escalation else {
            return Vec::new();
        };
        esc.by_category
            .get(category.as_str())
            .cloned()
            .unwrap_or_else(|| esc.default.clone())
    }

    /// The first person any of whose `chat[channel]` equals a `(channel,
    /// platform_id)` pair — the chat-binding fallback match.
    ///
    /// Purely a string equality over the `chat` table. NOTE the known fragility:
    /// `org.toml` may record a Telegram binding as a `@handle` while the platform
    /// binding table carries a numeric user id, so a `(telegram, "<numeric-id>")`
    /// pair will MISS `telegram = "@handle"`. Slack `U…` ids match directly. The
    /// S2 canonicalization of these bindings is a later stage; this matcher is
    /// deliberately exact so the mismatch surfaces rather than false-matches.
    pub fn person_for_bindings(&self, bindings: &[(String, String)]) -> Option<&str> {
        self.people
            .iter()
            .find(|p| {
                let Some(chat) = &p.chat else {
                    return false;
                };
                bindings.iter().any(|(channel, platform_id)| {
                    chat.get(channel).is_some_and(|v| v == platform_id)
                })
            })
            .map(|p| p.id.as_str())
    }
}

/// Derive the mint-authority [`WorkspaceRole`] from a bound person's resolved
/// grants (Decision C). Solo/unrestricted (Owner) and unknown/unbound (Viewer)
/// are handled by the callers that know those states.
fn derive_workspace_role(wildcard: bool, grants: &BTreeSet<RequestCategory>) -> WorkspaceRole {
    if wildcard || grants.contains(&RequestCategory::TaskSteer) {
        WorkspaceRole::Operator
    } else {
        WorkspaceRole::Viewer
    }
}

/// A resolved person's org-context authority: the mint-authority role plus the
/// typed grant set, ready to map onto the contract's share / suggestion authority
/// types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgContextAuthority2 {
    /// The mint-authority workspace role (Decision C).
    pub workspace_role: WorkspaceRole,
    /// The principal is authenticated (signed in).
    pub authenticated: bool,
    /// The principal resolves to a bound person (not an untrusted identity).
    pub bound_identity: bool,
    /// The resolved, project-scoped request-category grants.
    pub grants: BTreeSet<RequestCategory>,
    /// Whether a `"*"` wildcard grant applies (holds every category).
    pub wildcard: bool,
}

impl OrgContextAuthority2 {
    /// The unrestricted solo-developer authority: owner, holds every category.
    pub fn unrestricted() -> Self {
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Owner,
            authenticated: true,
            bound_identity: true,
            grants: RequestCategory::ALL.into_iter().collect(),
            wildcard: true,
        }
    }

    /// Whether this authority holds `cat` (directly or via the `"*"` wildcard).
    pub fn holds(&self, cat: RequestCategory) -> bool {
        self.wildcard || self.grants.contains(&cat)
    }

    /// Map onto the contract's [`OrgContextAuthority`] (the share-mint / effective
    /// capability input): `holds_task_steer` is `holds(TaskSteer)`.
    pub fn to_org_authority(&self) -> OrgContextAuthority {
        OrgContextAuthority {
            authenticated: self.authenticated,
            bound_identity: self.bound_identity,
            holds_task_steer: self.holds(RequestCategory::TaskSteer),
        }
    }

    /// Map onto the contract's [`SuggesterAuthority`] for a specific request
    /// category: `holds_grant` is `holds(cat)`.
    pub fn to_suggester_authority(&self, cat: RequestCategory) -> SuggesterAuthority {
        SuggesterAuthority {
            authenticated: self.authenticated,
            bound_identity: self.bound_identity,
            holds_grant: self.holds(cat),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
schema = "ah.org-context.v1"

[org]
name = "Metacraft Labs"
constraints_spec = "specs/Company/Operating-Constraints.md"

[[roles]]
id = "founder"
description = "Full authority over all request categories."
grants = ["*"]

[[roles]]
id = "product-owner"
description = "Owns product scope and GTM decisions for assigned projects."
grants = ["task.create", "feedback.answer", "product.decision", "publication.approve"]
projects = ["reprobuild", "reproos"]

[[roles]]
id = "contributor"
grants = ["task.create", "task.steer", "feedback.answer"]

[[people]]
id = "zahary"
name = "Zahary Karadjov"
roles = ["founder"]
chat = { telegram = "@zahary", slack = "U01234567" }
ah_user_ids = ["11111111-1111-1111-1111-111111111111"]

[[people]]
id = "maria"
name = "Maria I."
roles = ["product-owner"]
chat = { slack = "U09999999" }

[[people]]
id = "sam"
roles = ["contributor"]

[escalation]
"product.decision" = ["product-owner", "founder"]
"spend.approve" = ["founder"]
"publication.approve" = ["product-owner", "founder"]
default = ["founder"]

[spend]
founder = { monthly_usd = "unlimited" }
product-owner = { monthly_usd = 500 }
"#;

    #[test]
    fn full_schema_round_trips() {
        let ctx = parse(FULL).expect("full schema parses");
        assert_eq!(ctx.schema, SCHEMA_V1);

        let org = ctx.org.as_ref().expect("org meta present");
        assert_eq!(org.name.as_deref(), Some("Metacraft Labs"));
        assert_eq!(
            org.constraints_spec.as_deref(),
            Some("specs/Company/Operating-Constraints.md")
        );

        assert_eq!(ctx.roles.len(), 3);
        let po = ctx.roles.iter().find(|r| r.id == "product-owner").unwrap();
        assert_eq!(
            po.projects.as_deref(),
            Some(&["reprobuild".to_string(), "reproos".to_string()][..])
        );

        // ah_user_ids + chat parse.
        let zahary = ctx.people.iter().find(|p| p.id == "zahary").unwrap();
        assert_eq!(
            zahary.ah_user_ids.as_deref(),
            Some(&["11111111-1111-1111-1111-111111111111".to_string()][..])
        );
        assert_eq!(
            zahary.chat.as_ref().unwrap().get("telegram").map(String::as_str),
            Some("@zahary")
        );

        // Escalation splits `default` out of the category map.
        let esc = ctx.escalation.as_ref().expect("escalation present");
        assert_eq!(esc.default, vec!["founder".to_string()]);
        assert_eq!(
            esc.by_category.get("product.decision").unwrap(),
            &vec!["product-owner".to_string(), "founder".to_string()]
        );
        assert!(!esc.by_category.contains_key("default"));

        // Spend: "unlimited" and a numeric envelope.
        let spend = ctx.spend.as_ref().expect("spend present");
        assert_eq!(
            spend.0.get("founder").unwrap().monthly_usd,
            MonthlyUsd::Unlimited
        );
        assert_eq!(
            spend.0.get("product-owner").unwrap().monthly_usd,
            MonthlyUsd::Amount(500.0)
        );
    }

    #[test]
    fn escalation_chain_category_specific() {
        let ctx = parse(FULL).unwrap();
        // A category with an explicit chain returns that chain, in order.
        assert_eq!(
            ctx.escalation_chain(RequestCategory::ProductDecision),
            vec!["product-owner".to_string(), "founder".to_string()]
        );
        assert_eq!(
            ctx.escalation_chain(RequestCategory::SpendApprove),
            vec!["founder".to_string()]
        );
    }

    #[test]
    fn escalation_chain_falls_back_to_default() {
        let ctx = parse(FULL).unwrap();
        // A category with no explicit chain falls back to the default chain.
        assert!(!ctx.escalation.as_ref().unwrap().by_category.contains_key("task.create"));
        assert_eq!(
            ctx.escalation_chain(RequestCategory::TaskCreate),
            vec!["founder".to_string()]
        );
    }

    #[test]
    fn escalation_chain_empty_when_unconfigured() {
        // No `[escalation]` block at all: every category yields an empty chain.
        let doc = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "founder"
grants = ["*"]

[[people]]
id = "zahary"
roles = ["founder"]
"#;
        let ctx = parse(doc).unwrap();
        assert!(ctx.escalation.is_none());
        assert!(ctx.escalation_chain(RequestCategory::ProductDecision).is_empty());

        // The unrestricted solo context likewise has no one to escalate to.
        assert!(solo().escalation_chain(RequestCategory::ProductDecision).is_empty());
    }

    #[test]
    fn wrong_schema_is_rejected() {
        let doc = r#"schema = "ah.org-context.v2""#;
        match parse(doc) {
            Err(OrgContextError::UnsupportedSchema(v)) => assert_eq!(v, "ah.org-context.v2"),
            other => panic!("expected UnsupportedSchema, got {other:?}"),
        }
    }

    #[test]
    fn person_for_account_direct_match_and_miss() {
        let ctx = parse(FULL).unwrap();
        assert_eq!(
            ctx.person_for_account("11111111-1111-1111-1111-111111111111"),
            Some("zahary")
        );
        // A uuid nobody claims resolves to no person.
        assert_eq!(
            ctx.person_for_account("deadbeef-0000-0000-0000-000000000000"),
            None
        );
    }

    #[test]
    fn person_for_bindings_slack_match_and_telegram_miss() {
        let ctx = parse(FULL).unwrap();

        // Slack stores the canonical `U…` id in org.toml, so a Slack binding
        // matches directly.
        let slack = vec![("slack".to_string(), "U01234567".to_string())];
        assert_eq!(ctx.person_for_bindings(&slack), Some("zahary"));

        // KNOWN FRAGILITY: org.toml records `telegram = "@zahary"`, but a real
        // Telegram binding table carries a numeric user id. An exact match on the
        // numeric id MISSES the handle. Documented; S2 canonicalizes bindings.
        let telegram_numeric = vec![("telegram".to_string(), "123456789".to_string())];
        assert_eq!(ctx.person_for_bindings(&telegram_numeric), None);

        // The exact handle would match (shows the matcher itself is correct).
        let telegram_handle = vec![("telegram".to_string(), "@zahary".to_string())];
        assert_eq!(ctx.person_for_bindings(&telegram_handle), Some("zahary"));
    }

    #[test]
    fn decision_c_workspace_role_table() {
        // solo() ⇒ Owner.
        assert_eq!(
            solo().resolve("anyone", None).workspace_role,
            WorkspaceRole::Owner
        );

        let ctx = parse(FULL).unwrap();

        // A role with "*" ⇒ Operator.
        assert_eq!(
            ctx.resolve("zahary", None).workspace_role,
            WorkspaceRole::Operator
        );

        // A contributor role holding task.steer ⇒ Operator.
        assert_eq!(
            ctx.resolve("sam", None).workspace_role,
            WorkspaceRole::Operator
        );

        // A product-owner role WITHOUT task.steer ⇒ Viewer (in-scope project so
        // its grants resolve, but none is task.steer).
        assert_eq!(
            ctx.resolve("maria", Some("reprobuild")).workspace_role,
            WorkspaceRole::Viewer
        );

        // Unknown person ⇒ Viewer, unbound.
        let unknown = ctx.resolve("nobody", None);
        assert_eq!(unknown.workspace_role, WorkspaceRole::Viewer);
        assert!(!unknown.bound_identity);
    }

    #[test]
    fn project_scope_in_and_out_of_scope() {
        let ctx = parse(FULL).unwrap();

        // In scope: product-owner's grants apply for "reprobuild".
        let in_scope = ctx.resolve("maria", Some("reprobuild"));
        assert!(in_scope.holds(RequestCategory::ProductDecision));
        assert!(in_scope.holds(RequestCategory::PublicationApprove));

        // Out of scope: a different project ⇒ the scoped grants do not apply.
        let out = ctx.resolve("maria", Some("other-project"));
        assert!(!out.holds(RequestCategory::ProductDecision));
        assert!(out.grants.is_empty());

        // Founder's "*" is unscoped ⇒ holds everything regardless of project.
        let founder = ctx.resolve("zahary", Some("anything"));
        assert!(founder.holds(RequestCategory::OrgChange));
    }

    #[test]
    fn holds_and_authority_mappings() {
        let ctx = parse(FULL).unwrap();

        // Founder (unscoped "*") holds every category via the wildcard.
        let founder = ctx.resolve("zahary", None);
        assert!(founder.wildcard);
        assert!(founder.holds(RequestCategory::SpendApprove));
        let org_auth = founder.to_org_authority();
        assert!(org_auth.authenticated && org_auth.bound_identity && org_auth.holds_task_steer);
        let sugg = founder.to_suggester_authority(RequestCategory::ProductDecision);
        assert!(sugg.authenticated && sugg.bound_identity && sugg.holds_grant);

        // Contributor holds task.steer but not product.decision.
        let sam = ctx.resolve("sam", None);
        assert!(sam.holds(RequestCategory::TaskSteer));
        assert!(!sam.holds(RequestCategory::ProductDecision));
        assert!(sam.to_org_authority().holds_task_steer);
        assert!(!sam.to_suggester_authority(RequestCategory::ProductDecision).holds_grant);
        assert!(sam.to_suggester_authority(RequestCategory::TaskSteer).holds_grant);

        // Unbound principal: no grant, not bound.
        let nobody = ctx.resolve("nobody", None);
        assert!(!nobody.holds(RequestCategory::TaskCreate));
        let no_auth = nobody.to_org_authority();
        assert!(no_auth.authenticated && !no_auth.bound_identity && !no_auth.holds_task_steer);
    }

    #[test]
    fn unrestricted_authority_holds_all() {
        let auth = OrgContextAuthority2::unrestricted();
        assert_eq!(auth.workspace_role, WorkspaceRole::Owner);
        for cat in RequestCategory::ALL {
            assert!(auth.holds(cat));
        }
        assert!(auth.to_org_authority().holds_task_steer);
    }

    // ── Fail-closed validation regression tests ─────────────────────────────

    /// A minimal, fully valid document; each rejection test below starts from a
    /// small doc and introduces exactly one defect.
    const MINI: &str = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "r1"
grants = ["task.create"]

[[people]]
id = "p1"
roles = ["r1"]
"#;

    #[test]
    fn mini_document_is_valid() {
        parse(MINI).expect("the minimal document is accepted");
    }

    #[test]
    fn duplicate_role_id_is_rejected() {
        let doc = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "dup"
grants = []
[[roles]]
id = "dup"
grants = []
"#;
        match parse(doc) {
            Err(OrgContextError::DuplicateId { kind, id }) => {
                assert_eq!(kind, "role");
                assert_eq!(id, "dup");
            }
            other => panic!("expected DuplicateId(role), got {other:?}"),
        }
    }

    #[test]
    fn duplicate_person_id_is_rejected() {
        let doc = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "r1"
grants = []
[[people]]
id = "dup"
roles = []
[[people]]
id = "dup"
roles = []
"#;
        match parse(doc) {
            Err(OrgContextError::DuplicateId { kind, id }) => {
                assert_eq!(kind, "person");
                assert_eq!(id, "dup");
            }
            other => panic!("expected DuplicateId(person), got {other:?}"),
        }
    }

    #[test]
    fn dangling_role_ref_from_people_is_rejected() {
        let doc = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "r1"
grants = []
[[people]]
id = "p1"
roles = ["ghost"]
"#;
        match parse(doc) {
            Err(OrgContextError::UndefinedRole { referrer, role }) => {
                assert!(referrer.contains("person"), "referrer was {referrer:?}");
                assert_eq!(role, "ghost");
            }
            other => panic!("expected UndefinedRole from a person, got {other:?}"),
        }
    }

    #[test]
    fn dangling_role_ref_from_escalation_is_rejected() {
        let doc = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "r1"
grants = []
[escalation]
"task.create" = ["ghost"]
"#;
        match parse(doc) {
            Err(OrgContextError::UndefinedRole { referrer, role }) => {
                assert!(referrer.contains("escalation"), "referrer was {referrer:?}");
                assert_eq!(role, "ghost");
            }
            other => panic!("expected UndefinedRole from escalation, got {other:?}"),
        }
    }

    #[test]
    fn dangling_role_ref_from_escalation_default_is_rejected() {
        let doc = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "r1"
grants = []
[escalation]
default = ["ghost"]
"#;
        match parse(doc) {
            Err(OrgContextError::UndefinedRole { referrer, role }) => {
                assert!(referrer.contains("default"), "referrer was {referrer:?}");
                assert_eq!(role, "ghost");
            }
            other => panic!("expected UndefinedRole from escalation default, got {other:?}"),
        }
    }

    #[test]
    fn dangling_role_ref_from_spend_is_rejected() {
        let doc = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "r1"
grants = []
[spend]
ghost = { monthly_usd = 100 }
"#;
        match parse(doc) {
            Err(OrgContextError::UndefinedRole { referrer, role }) => {
                assert!(referrer.contains("spend"), "referrer was {referrer:?}");
                assert_eq!(role, "ghost");
            }
            other => panic!("expected UndefinedRole from spend, got {other:?}"),
        }
    }

    #[test]
    fn malformed_grant_is_rejected() {
        let doc = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "r1"
grants = ["not.a.category"]
"#;
        match parse(doc) {
            Err(OrgContextError::MalformedGrant { role, grant }) => {
                assert_eq!(role, "r1");
                assert_eq!(grant, "not.a.category");
            }
            other => panic!("expected MalformedGrant, got {other:?}"),
        }
    }

    #[test]
    fn malformed_escalation_category_is_rejected() {
        let doc = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "r1"
grants = []
[escalation]
"bogus.key" = ["r1"]
"#;
        match parse(doc) {
            Err(OrgContextError::MalformedEscalationCategory { key }) => {
                assert_eq!(key, "bogus.key");
            }
            other => panic!("expected MalformedEscalationCategory, got {other:?}"),
        }
    }

    #[test]
    fn malformed_spend_value_is_rejected() {
        // A `monthly_usd` string other than "unlimited" is rejected while the raw
        // document deserializes (via `MonthlyUsd`), so the whole parse fails.
        let doc = r#"
schema = "ah.org-context.v1"
[[roles]]
id = "r1"
grants = []
[spend]
r1 = { monthly_usd = "gazillion" }
"#;
        match parse(doc) {
            Err(OrgContextError::Parse(_)) => {}
            other => panic!("expected a Parse error for a malformed spend value, got {other:?}"),
        }
    }

    #[test]
    fn schema_gate_cannot_be_bypassed() {
        // `OrgContext` intentionally does not implement `Deserialize`, so a caller
        // cannot `toml::from_str::<OrgContext>` to skip the version check (that is
        // enforced at compile time). A structurally valid document that simply
        // omits `schema` is therefore still rejected by the only public entry
        // point, `parse` — the version check runs before an `OrgContext` exists.
        let doc = r#"
[[roles]]
id = "r1"
grants = ["task.create"]
[[people]]
id = "p1"
roles = ["r1"]
"#;
        match parse(doc) {
            Err(OrgContextError::UnsupportedSchema(v)) => assert_eq!(v, ""),
            other => panic!("expected UnsupportedSchema for a schema-less document, got {other:?}"),
        }
    }

    #[test]
    fn parse_lenient_accepts_schemaless_subset_documents() {
        // The legacy Extras-Marketplace path: a subset document with no `schema`
        // key is accepted (but is not an authority-mint path).
        let doc = r#"
[[roles]]
id = "r1"
grants = ["task.create"]
[[people]]
id = "p1"
roles = ["r1"]
"#;
        let ctx = parse_lenient(doc).expect("lenient parse accepts a schema-less subset");
        assert_eq!(ctx.schema, "");
        assert!(!ctx.is_unrestricted());
        assert_eq!(ctx.people.len(), 1);
    }

    #[test]
    fn load_for_workspace_absent_is_none() {
        let dir = std::env::temp_dir().join(format!("ah-org-ctx-{}", std::process::id()));
        // A directory with no .ah/org/org.toml resolves to None (solo default).
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load_for_workspace(&dir).unwrap().is_none());
    }
}
