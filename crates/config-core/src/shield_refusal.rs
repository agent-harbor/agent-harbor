// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The secret shielding modes a resolved configuration asks for, and the
//! refusal of the ones no launch gets (`specs/Outbound-Secret-Shielding.md`
//! § "Launches that are refused").
//!
//! `mode = "strict"` is refused wherever it stands, also where another layer's
//! lower value wins the merge or pins the key: who wrote it is not given less
//! than they asked for without a word. A connector's department patterns are
//! not a mode anybody declared, and are not looked at here.

use crate::provenance::{Provenance, Scope};
use crate::{LayerFault, LayerLoadError, LayerLoadErrorKind};
use ah_config_types::secret_shielding::SecretShieldMode;

/// The configuration key of the mode.
pub const MODE_KEY: &str = "secret-shielding.mode";

/// The environment variable that chooses the mode.
pub const MODE_VARIABLE: &str = "AH_SECRET_SHIELD_MODE";

/// What every refusal of `strict` says.
pub const STRICT_IS_UNAVAILABLE: &str =
    "secret shielding mode `strict` is not available, so nothing was started";

/// What `value`, the text of [`MODE_VARIABLE`], asks for; unset and empty ask
/// for nothing.
///
/// # Errors
///
/// The value is not text or not a mode.
pub fn mode_of_variable(
    value: Option<&std::ffi::OsStr>,
) -> Result<SecretShieldMode, UnknownShieldMode> {
    let Some(value) = value else {
        return Ok(SecretShieldMode::Off);
    };
    let text = value.to_str().ok_or(UnknownShieldMode)?.trim();
    if text.is_empty() {
        return Ok(SecretShieldMode::Off);
    }
    text.parse().map_err(|_| UnknownShieldMode)
}

/// [`MODE_VARIABLE`] holds something that is no mode. The value is not
/// repeated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("AH_SECRET_SHIELD_MODE is set to something other than `off` or `on`")]
pub struct UnknownShieldMode;

/// `scope` in the words of a refusal.
#[must_use]
pub fn place_of(scope: Scope) -> &'static str {
    match scope {
        Scope::BuiltIn => "the built-in defaults",
        Scope::System => "the system configuration file",
        Scope::Managed => "the administrator's configuration file",
        Scope::DbOrg => "the organization's settings on the server",
        Scope::DbTeam => "the team's settings on the server",
        Scope::WorkspaceFile => "the workspace file",
        Scope::User => "the user's configuration file",
        Scope::DbWorkspace => "the workspace's settings on the server",
        Scope::Repo => "the repository's configuration file",
        Scope::DbRepo => "the repository's settings on the server",
        Scope::RepoUser => "the repository's configuration file for this user",
        Scope::Env => "the environment",
        Scope::CliConfig => "the file given with `--config`",
        Scope::Flags => "the command line",
    }
}

/// Why no launch goes on under this configuration: a layer asks for `strict`,
/// or a layer is there and what it asks for cannot be told. `None` when neither
/// holds. The text names the place, in the words of `place`, and no value.
#[must_use]
pub fn refusal(
    provenance: &Provenance,
    layer_errors: &[LayerLoadError],
    place: &dyn Fn(Scope) -> String,
) -> Option<(Scope, String)> {
    let lists = [&provenance.changes, &provenance.dropped];
    let asked = lists.into_iter().filter_map(|list| list.get(MODE_KEY)).flatten();
    for (scope, value) in asked {
        let known = value.as_str().is_some_and(|word| matches!(word, "off" | "on"));
        if !known {
            return Some((
                *scope,
                format!(
                    "refusing to launch: {} sets `{MODE_KEY}`; {STRICT_IS_UNAVAILABLE}. Write \
                     `mode = \"on\"` or `mode = \"off\"` under `[secret-shielding]` there",
                    place(*scope)
                ),
            ));
        }
    }
    let unknown = layer_errors.iter().find(|error| may_ask_for_shielding(error))?;
    Some((
        unknown.scope,
        format!(
            "refusing to launch: {} cannot be used as it is, and what it asks of secret \
             shielding is not known; nothing was started. Correct that file",
            place(unknown.scope)
        ),
    ))
}

/// Whether the layer that could not be used may say something about the
/// shield. A file with a mistake that never names the shield asks nothing of it,
/// and a system file this user may not read stops nobody's launch, as for every
/// other key: it is reported and contributes nothing.
fn may_ask_for_shielding(error: &LayerLoadError) -> bool {
    match error.kind {
        LayerLoadErrorKind::Unreadable => error.scope != Scope::System,
        // The path of a workspace file may name a revision, which nothing here can
        // read; its mistake is reported, as for every other key.
        LayerLoadErrorKind::Invalid => match std::fs::read_to_string(&error.path) {
            Ok(text) => text.contains("shielding"),
            Err(_) => error.scope != Scope::WorkspaceFile,
        },
        LayerLoadErrorKind::ValueIgnored => error.faults.iter().any(|fault| {
            matches!(fault, LayerFault::Key { key, .. } if key.starts_with("secret-shielding"))
        }),
    }
}
