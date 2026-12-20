// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An organization's inbound agent policies on the hub: reading them (with
//! the built-ins written the first time), creating, editing and deleting them
//! (`specs/Inbound-Agent-Policies.md` § "Built-in policies", "The built-ins'
//! values" and "The template's fields"; milestone Inbound-Agent-Policies M0).
//!
//! This is the one writer of `inbound_agent_policies` the routes call, so the
//! rules the spec puts on a policy hold here, whoever asks:
//!
//! - **Templates are checked** against their shape, both as written and
//!   filled from the organization's `quarantine` (a field left out takes its
//!   value, so a starting point inherited into a `"none"` workspace is
//!   refused as one written there).
//! - **Built-ins are written on first read.** Every read and write first
//!   writes the five built-ins the organization lacks; the store's
//!   `ON CONFLICT DO NOTHING` makes that safe to repeat and to race.
//! - **Protected built-ins only get stronger.** `quarantine` and
//!   `voice-ambient` keep their match and priority, every template field must
//!   be no weaker than before
//!   ([`ah_config_types::inbound_policy::check_strengthening`]), and neither
//!   is ever deleted (nor is any built-in: the store refuses that itself).
//! - **Edits are versioned.** An edit names the version it read, and a stale
//!   one is refused rather than overwriting a newer edit.
//!
//! Who may call these is decided above it: a policy change is `org.change`
//! gated (§ "Resolution"), and the routes that check that come with a later
//! milestone.

use ah_config_types::inbound_policy::{
    InboundPolicyEntry, InboundPolicyMatch, InboundPolicyTemplate, TemplateRefusal, built_in,
    built_in_policies, check_strengthening, fill_template, is_protected_built_in,
    quarantine_template, validate_policy, validate_template,
};
use ah_local_db::inbound_policies::{
    InboundPolicyMatchRow, InboundPolicyRow, InboundPolicyStore, PolicyDeletion,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Who wrote the built-ins, as their `created_by`.
pub const BUILT_IN_AUTHOR: &str = "system";

/// A policy as the service gives it: typed, and as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct InboundPolicy {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub matching: InboundPolicyMatch,
    pub priority: i64,
    /// The template as written; [`fill_template`] gives the values it inherits.
    pub template: InboundPolicyTemplate,
    pub version: i64,
    pub built_in: bool,
    pub created_by: String,
    pub updated_at: String,
}

/// Why a policy operation was refused.
#[derive(Debug, thiserror::Error)]
pub enum InboundPolicyError {
    /// The template, or the policy as a whole, is outside its shape.
    #[error("the policy is refused: {0}")]
    Refused(#[from] TemplateRefusal),
    /// The organization already has a policy of that name.
    #[error("the organization already has a policy named {0:?}")]
    NameTaken(String),
    /// A protected built-in's match or priority is fixed.
    #[error("the {field} of {name:?} cannot be changed")]
    BuiltInFixed { name: String, field: &'static str },
    /// A built-in is never deleted.
    #[error("{0:?} is a built-in policy and cannot be deleted")]
    BuiltInNotDeletable(String),
    #[error("no such policy")]
    NotFound,
    /// The policy changed since the version the edit names.
    #[error("the policy changed since version {expected}; read it again")]
    Stale { expected: i64 },
    /// A stored row the service cannot read back.
    #[error("the stored policy {id} is unreadable: {reason}")]
    Corrupt { id: String, reason: String },
    #[error(transparent)]
    Database(#[from] ah_local_db::Error),
}

pub type Result<T> = std::result::Result<T, InboundPolicyError>;

/// The inbound agent policies of the organizations in one database.
pub struct InboundPolicies<'a> {
    store: InboundPolicyStore<'a>,
}

impl<'a> InboundPolicies<'a> {
    pub fn new(store: InboundPolicyStore<'a>) -> Self {
        Self { store }
    }

    pub fn for_database(database: &'a ah_local_db::Database) -> Self {
        Self::new(InboundPolicyStore::for_database(database))
    }

    /// The organization's policies, by name; the built-ins it lacks are
    /// written first.
    pub async fn list(&self, org_id: &str) -> Result<Vec<InboundPolicy>> {
        self.ensure_built_ins(org_id).await?;
        self.store.list(org_id).await?.iter().map(policy_from_row).collect()
    }

    /// One of the organization's policies.
    pub async fn get(&self, org_id: &str, id: &str) -> Result<Option<InboundPolicy>> {
        self.ensure_built_ins(org_id).await?;
        self.store.get(org_id, id).await?.as_ref().map(policy_from_row).transpose()
    }

    /// The organization's policy of that name.
    pub async fn get_by_name(&self, org_id: &str, name: &str) -> Result<Option<InboundPolicy>> {
        Ok(self.list(org_id).await?.into_iter().find(|policy| policy.name == name))
    }

    /// Create a policy at version 1 and return it.
    pub async fn create(
        &self,
        org_id: &str,
        created_by: &str,
        entry: &InboundPolicyEntry,
    ) -> Result<InboundPolicy> {
        self.ensure_built_ins(org_id).await?;
        let quarantine = self.quarantine_filled(org_id).await?;
        check(&entry.matching, &entry.template, &quarantine)?;
        let row = InboundPolicyRow {
            id: uuid::Uuid::now_v7().to_string(),
            org_id: org_id.to_string(),
            name: entry.name.clone(),
            matching: match_row(&entry.matching),
            priority: entry.priority,
            template: template_json(&entry.template)?,
            version: 1,
            built_in: false,
            created_by: created_by.to_string(),
            updated_at: String::new(),
        };
        // The name is checked by the same statement that writes it: of two
        // concurrent creates, the second writes nothing.
        if self.store.insert_missing(std::slice::from_ref(&row)).await? == 0 {
            return Err(InboundPolicyError::NameTaken(entry.name.clone()));
        }
        self.store
            .get(org_id, &row.id)
            .await?
            .as_ref()
            .map(policy_from_row)
            .transpose()?
            .ok_or(InboundPolicyError::NotFound)
    }

    /// Replace a policy's match, priority and template, if it is still at
    /// `expected_version`, and return it at its new version. A protected
    /// built-in keeps its match and priority and may only be strengthened.
    pub async fn update(
        &self,
        org_id: &str,
        id: &str,
        expected_version: i64,
        matching: &InboundPolicyMatch,
        priority: i64,
        template: &InboundPolicyTemplate,
    ) -> Result<InboundPolicy> {
        self.ensure_built_ins(org_id).await?;
        let current = self
            .store
            .get(org_id, id)
            .await?
            .as_ref()
            .map(policy_from_row)
            .transpose()?
            .ok_or(InboundPolicyError::NotFound)?;
        if current.version != expected_version {
            return Err(InboundPolicyError::Stale {
                expected: expected_version,
            });
        }
        // `quarantine` inherits from the shipped values, every other policy
        // from the organization's quarantine.
        let fallback = if current.name == built_in::QUARANTINE {
            quarantine_template()
        } else {
            self.quarantine_filled(org_id).await?
        };
        check(matching, template, &fallback)?;
        if current.built_in && is_protected_built_in(&current.name) {
            if *matching != current.matching {
                return Err(InboundPolicyError::BuiltInFixed {
                    name: current.name,
                    field: "match",
                });
            }
            if priority != current.priority {
                return Err(InboundPolicyError::BuiltInFixed {
                    name: current.name,
                    field: "priority",
                });
            }
            check_strengthening(&current.template, template, &fallback)?;
        }
        let written = self
            .store
            .update(
                org_id,
                id,
                expected_version,
                &match_row(matching),
                priority,
                &template_json(template)?,
            )
            .await?;
        if !written {
            return Err(InboundPolicyError::Stale {
                expected: expected_version,
            });
        }
        self.store
            .get(org_id, id)
            .await?
            .as_ref()
            .map(policy_from_row)
            .transpose()?
            .ok_or(InboundPolicyError::NotFound)
    }

    /// Delete a policy that is not a built-in.
    pub async fn delete(&self, org_id: &str, id: &str) -> Result<()> {
        self.ensure_built_ins(org_id).await?;
        match self.store.delete(org_id, id).await? {
            PolicyDeletion::Deleted => Ok(()),
            PolicyDeletion::NotFound => Err(InboundPolicyError::NotFound),
            PolicyDeletion::BuiltIn => {
                let name =
                    self.store.get(org_id, id).await?.map(|row| row.name).unwrap_or_default();
                Err(InboundPolicyError::BuiltInNotDeletable(name))
            }
        }
    }

    /// Write the built-ins the organization lacks; returns how many.
    pub async fn ensure_built_ins(&self, org_id: &str) -> Result<u64> {
        let rows = built_in_policies()
            .iter()
            .map(|entry| {
                Ok(InboundPolicyRow {
                    id: uuid::Uuid::now_v7().to_string(),
                    org_id: org_id.to_string(),
                    name: entry.name.clone(),
                    matching: match_row(&entry.matching),
                    priority: entry.priority,
                    template: template_json(&entry.template)?,
                    version: 1,
                    built_in: true,
                    created_by: BUILT_IN_AUTHOR.to_string(),
                    updated_at: String::new(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(self.store.insert_missing(&rows).await?)
    }

    /// The organization's `quarantine`, filled from the shipped values: what
    /// every other policy's left-out fields take.
    async fn quarantine_filled(&self, org_id: &str) -> Result<InboundPolicyTemplate> {
        let rows = self.store.list(org_id).await?;
        let own = rows
            .iter()
            .find(|row| row.name == built_in::QUARANTINE)
            .map(policy_from_row)
            .transpose()?
            .map(|policy| policy.template)
            .unwrap_or_default();
        Ok(fill_template(&own, &quarantine_template()))
    }
}

/// The checks every written policy passes: its shape, what depends on its
/// match, and the template filled as it will be used.
fn check(
    matching: &InboundPolicyMatch,
    template: &InboundPolicyTemplate,
    fallback: &InboundPolicyTemplate,
) -> std::result::Result<(), TemplateRefusal> {
    validate_policy(matching, template)?;
    validate_template(&fill_template(template, fallback))
}

fn template_json(template: &InboundPolicyTemplate) -> Result<String> {
    serde_json::to_string(template).map_err(|error| InboundPolicyError::Database(error.into()))
}

/// A unit enum as the string the configuration and the table use.
fn as_name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        other => unreachable!("a match dimension serializes as a string, not {other:?}"),
    }
}

fn from_name<T: DeserializeOwned>(
    id: &str,
    field: &str,
    name: Option<&String>,
) -> Result<Option<T>> {
    name.map(|name| {
        serde_json::from_value(serde_json::Value::String(name.clone())).map_err(|_| {
            InboundPolicyError::Corrupt {
                id: id.to_string(),
                reason: format!("{field} {name:?}"),
            }
        })
    })
    .transpose()
}

fn match_row(matching: &InboundPolicyMatch) -> InboundPolicyMatchRow {
    InboundPolicyMatchRow {
        channel_type: matching.channel_type.clone(),
        install_id: matching.install_id,
        conversation_kind: matching.conversation_kind.as_ref().map(as_name),
        binding_state: matching.binding_state.as_ref().map(as_name),
        grant_tier: matching.grant_tier.clone(),
        message_kind: matching.message_kind.as_ref().map(as_name),
        input_mode: matching.input_mode.as_ref().map(as_name),
        speaker_state: matching.speaker_state.clone(),
        endpoint_id: matching.endpoint.clone(),
    }
}

fn policy_from_row(row: &InboundPolicyRow) -> Result<InboundPolicy> {
    let m = &row.matching;
    let matching = InboundPolicyMatch {
        channel_type: m.channel_type.clone(),
        install_id: m.install_id,
        conversation_kind: from_name(&row.id, "conversation_kind", m.conversation_kind.as_ref())?,
        binding_state: from_name(&row.id, "binding_state", m.binding_state.as_ref())?,
        grant_tier: m.grant_tier.clone(),
        message_kind: from_name(&row.id, "message_kind", m.message_kind.as_ref())?,
        input_mode: from_name(&row.id, "input_mode", m.input_mode.as_ref())?,
        speaker_state: m.speaker_state.clone(),
        endpoint: m.endpoint_id.clone(),
    };
    let value: serde_json::Value =
        serde_json::from_str(&row.template).map_err(|error| InboundPolicyError::Corrupt {
            id: row.id.clone(),
            reason: error.to_string(),
        })?;
    let template = ah_config_types::inbound_policy::parse_template(&value).map_err(|refusal| {
        InboundPolicyError::Corrupt {
            id: row.id.clone(),
            reason: refusal.to_string(),
        }
    })?;
    Ok(InboundPolicy {
        id: row.id.clone(),
        org_id: row.org_id.clone(),
        name: row.name.clone(),
        matching,
        priority: row.priority,
        template,
        version: row.version,
        built_in: row.built_in,
        created_by: row.created_by.clone(),
        updated_at: row.updated_at.clone(),
    })
}
