// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's half of the launches refused because the secret shielding asked
//! for would not be what the agent gets
//! (`specs/Outbound-Secret-Shielding.md` § "Launches that are refused").
//!
//! A session this server starts itself is checked by its own launch, which
//! resolves the task's configuration with every database layer. Two things only
//! the server knows: what a request or an execution profile asks for, which a
//! launch is not told, and the settings of a session placed on an executor,
//! where no proxy wraps the agent.
//!
//! The texts go to another computer: they name a place, and neither a value nor
//! a path.

use ah_config_types::secret_shielding::{SecretShieldMode, SecretShieldingConfig, SecretSource};
use ah_local_db::SessionConfigScope;
use config_core::shield_refusal::{MODE_KEY, MODE_VARIABLE, mode_of_variable, place_of};

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// Why a session with `shielding` in its request or profile is not created:
/// what it asks for does not reach the session. `None` when it asks for
/// nothing.
#[must_use]
pub fn refusal_of_a_request(shielding: &SecretShieldingConfig) -> Option<&'static str> {
    let nothing = matches!(shielding.mode, None | Some(SecretShieldMode::Off))
        && shielding.patterns != Some(true)
        && shielding.secrets.iter().all(SecretSource::is_empty);
    if nothing {
        return None;
    }
    if shielding.mode == Some(SecretShieldMode::Strict) {
        return Some("mode: `strict` is not available, so nothing was started; leave it out");
    }
    Some(
        "a request or an execution profile cannot turn secret shielding on, so nothing was \
         started; set `[secret-shielding]` in the configuration of the organization, the \
         workspace or the repository",
    )
}

/// Refuse a request whose `secretShielding` asks for something, before anything
/// is stored, forwarded or started for it.
///
/// # Errors
///
/// `400` with [`refusal_of_a_request`].
pub(crate) fn refuse_a_request(shielding: Option<&SecretShieldingConfig>) -> ServerResult<()> {
    match shielding.and_then(refusal_of_a_request) {
        Some(why) => Err(ServerError::BadRequest(format!("secretShielding: {why}"))),
        None => Ok(()),
    }
}

/// Why no session is placed on an executor under `resolved` and the server's
/// own `variable`: secret shielding is on, or its settings cannot be told.
fn refusal_of_a_placement(
    resolved: &config_core::Resolved,
    variable: Option<&std::ffi::OsStr>,
) -> Option<String> {
    let refused = config_core::shield_refusal::refusal(
        &resolved.provenance,
        &resolved.layer_errors,
        &|scope| place_of(scope).to_string(),
    );
    if let Some((_, why)) = refused {
        return Some(why);
    }
    let place = match mode_of_variable(variable) {
        Err(unknown) => {
            return Some(format!(
                "refusing to launch: {unknown}; nothing was started"
            ));
        }
        Ok(SecretShieldMode::On | SecretShieldMode::Strict) => MODE_VARIABLE,
        Ok(SecretShieldMode::Off) => {
            let mode = resolved.json.pointer("/secret-shielding/mode");
            if mode.is_none_or(|mode| mode == "off") {
                return None;
            }
            let winner = resolved.provenance.winner.get(MODE_KEY);
            winner.map_or("the configuration", |scope| place_of(*scope))
        }
    };
    Some(format!(
        "refusing to launch: secret shielding is on ({place}), and a session placed on an \
         executor runs without the proxy that masks; nothing was started. To place sessions \
         without it, write `mode = \"off\"` under `[secret-shielding]` there, or unset the \
         server's variable"
    ))
}

/// Refuse to place a session on an executor or in a guest when the settings
/// this server knows for `scope` ask for secret shielding. The settings of the
/// checkout are the executor's to look at (`execute_agent`).
///
/// # Errors
///
/// `400` with the refusal; an internal error when the settings cannot be read.
pub(crate) async fn refuse_a_placement(
    state: &AppState,
    scope: &SessionConfigScope,
) -> ServerResult<()> {
    let resolved = async {
        let inputs =
            crate::task_config::gather_task_config_inputs(state.db.as_ref(), scope, None).await?;
        crate::task_config::resolve_task_configuration_blocking(inputs, Vec::new()).await
    };
    let resolved = resolved.await.map_err(|error| {
        tracing::error!("the shield settings of a placed session cannot be read: {error:#}");
        ServerError::Internal(
            "whether the session has to be shielded cannot be read, so it is not started".into(),
        )
    })?;
    let variable = std::env::var_os(MODE_VARIABLE);
    match refusal_of_a_placement(&resolved, variable.as_deref()) {
        Some(why) => Err(ServerError::BadRequest(why)),
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "shield_refusal_tests.rs"]
mod tests;
