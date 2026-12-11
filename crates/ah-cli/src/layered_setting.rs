// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The post-merge resolution of a precedence-participating **enum setting**
//! whose environment variable and file key are spelled differently, such as
//! `--priority` (`AH_PRIORITY`, `[inbox] default-priority`) and
//! `--auto-answer-timing` (`AH_AUTO_ANSWER_TIMING`,
//! `[manager] auto-answer-timing`).
//!
//! The environment layer turns `AH_<NAME>` into the top-level key `<name>`
//! (`AH_` stripped, kebab-cased), while every file spells the setting under
//! its section, so the merged document holds the two under different keys and
//! cannot say which won. The resolver reads both from the provenance instead,
//! where each value carries the [`Scope`] that set it, and ranks them by that
//! scope exactly as the merge ranks layers (`specs/Configuration.md`): the
//! environment above the repo-user, repo, user and system files, and the
//! `--config` file above the environment. Reading the provenance is also what
//! lets an invalid value be reported with the layer that holds it, which the
//! merged document has already forgotten.
//!
//! The environment's key is honoured only from the environment layer: a file
//! that writes the bare top-level key has not used the setting's file
//! spelling, so it does not pose as the environment.

use anyhow::{Result, bail};
use config_core::Scope;
use config_core::provenance::Provenance;
use std::fmt::Display;
use std::str::FromStr;

/// How one setting is spelled on its non-flag surfaces, and how its errors
/// name it.
#[derive(Debug, Clone, Copy)]
pub struct LayeredSetting {
    /// The environment variable (`AH_PRIORITY`).
    pub env_var: &'static str,
    /// The merged-document key the environment layer produces for it
    /// (`priority`).
    pub env_key: &'static str,
    /// How an invalid environment value names the setting
    /// (`session priority`).
    pub env_label: &'static str,
    /// The dotted key every file layer spells it with
    /// (`inbox.default-priority`).
    pub file_key: &'static str,
    /// How an invalid file value names the setting
    /// (`[inbox] default-priority`).
    pub file_label: &'static str,
    /// The accepted values, for a value that is not a string
    /// (`one of urgent, high, normal, low`).
    pub expected: &'static str,
}

impl LayeredSetting {
    /// A setting no environment variable maps, such as
    /// `[notifications] monitor-rearm-max`: only the file layers (and the
    /// `--config` file) set it, under `file_key`. Its environment spelling is
    /// empty, and the environment layer is not read for it.
    pub const fn file_only(
        file_key: &'static str,
        file_label: &'static str,
        expected: &'static str,
    ) -> Self {
        Self {
            env_var: "",
            env_key: "",
            env_label: "",
            file_key,
            file_label,
            expected,
        }
    }

    /// The value the highest layer set, with that layer's scope; `None` when
    /// no layer set one.
    ///
    /// Every layer's value is validated, including the ones a higher layer
    /// overrides: a broken configuration is reported when it is first read,
    /// not on the day the higher layer is removed.
    pub fn effective<T>(&self, provenance: &Provenance) -> Result<Option<(Scope, T)>>
    where
        T: FromStr,
        T::Err: Display,
    {
        self.effective_of(provenance, Accept::Strings)
    }

    /// [`Self::effective`] for a setting that is a switch, which a file
    /// writes as a TOML boolean (`model-fallback = false`) and the
    /// environment as its text: a boolean is read as its text, and the
    /// setting's own parser still decides whether it is valid.
    pub fn effective_flag<T>(&self, provenance: &Provenance) -> Result<Option<(Scope, T)>>
    where
        T: FromStr,
        T::Err: Display,
    {
        self.effective_of(provenance, Accept::Bools)
    }

    /// [`Self::effective`] for a setting that is a count, which a file may
    /// write as a TOML number (`max-tokens-in-fork = 60000`): a number is
    /// read as its text, and the setting's own parser still decides whether
    /// it is valid.
    pub fn effective_count<T>(&self, provenance: &Provenance) -> Result<Option<(Scope, T)>>
    where
        T: FromStr,
        T::Err: Display,
    {
        self.effective_of(provenance, Accept::Numbers)
    }

    fn effective_of<T>(&self, provenance: &Provenance, accept: Accept) -> Result<Option<(Scope, T)>>
    where
        T: FromStr,
        T::Err: Display,
    {
        // A file-only setting has no environment spelling to read.
        let mut set = if self.env_key.is_empty() {
            Vec::new()
        } else {
            self.validated(provenance, self.env_key, true, accept)?
        };
        set.extend(self.validated(provenance, self.file_key, false, accept)?);
        // A stable sort keeps each scope's own order (`changes` lists layers
        // lowest precedence first), so the last entry is the effective value.
        set.sort_by_key(|(scope, _)| *scope);
        Ok(set.pop())
    }

    /// Every value `key` was set to, each validated. For the environment's
    /// key, only the environment layer's value counts.
    fn validated<T>(
        &self,
        provenance: &Provenance,
        key: &str,
        env_only: bool,
        accept: Accept,
    ) -> Result<Vec<(Scope, T)>>
    where
        T: FromStr,
        T::Err: Display,
    {
        let Some(changes) = provenance.changes.get(key) else {
            return Ok(Vec::new());
        };
        let label = if env_only {
            self.env_label
        } else {
            self.file_label
        };
        let mut values = Vec::with_capacity(changes.len());
        for (scope, value) in changes {
            if env_only && *scope != Scope::Env {
                continue;
            }
            let text = match value {
                serde_json::Value::String(text) => Some(text.clone()),
                serde_json::Value::Number(number) if accept == Accept::Numbers => {
                    Some(number.to_string())
                }
                serde_json::Value::Bool(flag) if accept == Accept::Bools => Some(flag.to_string()),
                _ => None,
            };
            match text.as_deref().map(str::parse::<T>) {
                Some(Ok(parsed)) => values.push((*scope, parsed)),
                Some(Err(error)) => {
                    bail!("invalid {label} in {}: {error}", self.layer_label(*scope))
                }
                None => bail!(
                    "invalid {label} in {}: expected a string, {}; got {value}",
                    self.layer_label(*scope),
                    self.expected
                ),
            }
        }
        Ok(values)
    }

    /// The layer, as a user would look for it.
    pub fn layer_label(&self, scope: Scope) -> String {
        match scope {
            Scope::Env => format!("the {} environment variable", self.env_var),
            Scope::Flags => "the command-line flags".to_string(),
            Scope::CliConfig => "the --config file".to_string(),
            other => format!("the {} configuration layer", other.policy_tag()),
        }
    }
}

/// Which non-string values a file layer may hold for a setting: each is read
/// as its text, and the setting's own parser decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Accept {
    /// Strings only.
    Strings,
    /// Strings and TOML numbers (a count).
    Numbers,
    /// Strings and TOML booleans (a switch).
    Bools,
}
