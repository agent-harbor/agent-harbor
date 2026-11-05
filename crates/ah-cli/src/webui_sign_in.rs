// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The WebUI sign-in settings of the OSS single-user hub, read from the user
//! configuration (Self-Hosted-Fleet §3.9, step 2b).
//!
//! Two keys, both under `[webui]`:
//!
//! - `sign-in`: `"password"` (the default), `"passkey"` or `"password+passkey"`.
//!   An unrecognised value is read as `"password+passkey"`, the stricter one, and
//!   logged, so a typo never quietly drops the second factor.
//! - `assigned-name`: the home name the inventory assigned to this hub
//!   (`<name>.home.arpa`). It is the passkey RP ID. Its rendering source is
//!   pending (OQ-PWL1); until it is set, no passkey is offered.

use std::path::PathBuf;

use ah_rest_server::webui_passkey::{
    WebuiSignInConfig, WebuiSignInMode, detect_passkey_relying_party,
};
use serde_json::Value;

/// The WebUI sign-in settings of this user's configuration, with the passkey
/// file kept at `passkey_file`. A configuration that fails to load requires both
/// factors and offers no passkey, so the hub signs no one in until it is fixed.
pub fn configured_webui_sign_in(passkey_file: PathBuf) -> WebuiSignInConfig {
    match crate::config::load_config(None, None, None) {
        Ok(config) => webui_sign_in_from(&config.resolved_json, passkey_file),
        Err(error) => {
            // The configured mode is unknown, so take the stricter one: a load
            // failure must not drop the second factor. With no relying party read,
            // the password step refuses and no passkey is offered.
            tracing::error!(
                error = %format!("{error:#}"),
                "could not load configuration; the WebUI requires both factors until it is fixed"
            );
            WebuiSignInConfig {
                mode: WebuiSignInMode::PasswordAndPasskey,
                relying_party: None,
                passkey_file: Some(passkey_file),
            }
        }
    }
}

/// The WebUI sign-in settings in `resolved`, the resolved configuration.
pub fn webui_sign_in_from(resolved: &Value, passkey_file: PathBuf) -> WebuiSignInConfig {
    let mode = match resolved.pointer("/webui/sign-in") {
        None => WebuiSignInMode::Password,
        Some(Value::String(text)) => WebuiSignInMode::parse(text).unwrap_or_else(|| {
            tracing::error!(
                value = %text,
                "webui.sign-in is not one of password, passkey, password+passkey; \
                 the WebUI requires both factors until it is fixed"
            );
            WebuiSignInMode::PasswordAndPasskey
        }),
        Some(_) => {
            tracing::error!("webui.sign-in must be a string; the WebUI requires both factors");
            WebuiSignInMode::PasswordAndPasskey
        }
    };
    let relying_party = detect_passkey_relying_party(resolved);
    if mode.offers_passkey() && relying_party.is_none() {
        tracing::warn!(
            "webui.sign-in offers a passkey but webui.assigned-name is not a home.arpa name; \
             passkey sign-in is off"
        );
    }
    WebuiSignInConfig {
        mode,
        relying_party,
        passkey_file: Some(passkey_file),
    }
}

#[cfg(test)]
mod tests {
    //! Pure tests of the configuration reader. They pass a JSON document in, so
    //! no configuration file or environment is involved.

    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn file() -> PathBuf {
        PathBuf::from("/nonexistent/webui-passkeys.json")
    }

    #[test]
    fn the_password_alone_is_the_default() {
        let config = webui_sign_in_from(&json!({}), file());
        assert_eq!(config.mode, WebuiSignInMode::Password);
        assert!(config.relying_party.is_none());
    }

    #[test]
    fn each_documented_mode_is_read() {
        let name = json!("macbook-2012.home.arpa");
        for (text, mode) in [
            ("password", WebuiSignInMode::Password),
            ("passkey", WebuiSignInMode::Passkey),
            ("password+passkey", WebuiSignInMode::PasswordAndPasskey),
        ] {
            let config = webui_sign_in_from(
                &json!({"webui": {"sign-in": text, "assigned-name": name}}),
                file(),
            );
            assert_eq!(config.mode, mode, "{text}");
            assert!(config.relying_party.is_some());
        }
    }

    #[test]
    fn an_unknown_mode_requires_both_factors() {
        let config = webui_sign_in_from(&json!({"webui": {"sign-in": "both"}}), file());
        assert_eq!(config.mode, WebuiSignInMode::PasswordAndPasskey);
        let config = webui_sign_in_from(&json!({"webui": {"sign-in": 1}}), file());
        assert_eq!(config.mode, WebuiSignInMode::PasswordAndPasskey);
    }

    #[test]
    fn a_passkey_mode_without_the_name_offers_no_passkey() {
        let config = webui_sign_in_from(&json!({"webui": {"sign-in": "passkey"}}), file());
        assert_eq!(config.mode, WebuiSignInMode::Passkey);
        assert!(!config.passkey_offered());
    }
}
