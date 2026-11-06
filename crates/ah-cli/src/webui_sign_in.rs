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
//!
//! Three more keys set the web sessions (WebUI-PRD WSIGN-AREQ4, WSIGN-AREQ5):
//!
//! - `session-idle-hours`: how long a browser-length session lives without a
//!   request, 1 to 168 (default 12).
//! - `keep-signed-in-days`: how long a "Keep me signed in" session lives
//!   without a request, 1 to 400 (default 30; browsers cap a cookie at 400 days,
//!   <https://httpwg.org/http-extensions/draft-ietf-httpbis-rfc6265bis.html#name-the-max-age-attribute>).
//! - `trusted-proxies`: the IP addresses of TLS proxies in front of the server,
//!   whose `X-Forwarded-Proto` and `X-Forwarded-For` are believed (default none).
//!
//! A value out of range or of the wrong type is replaced by the default and
//! logged as an error; an entry of `trusted-proxies` that is not an address is
//! dropped and logged.

use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use ah_rest_server::webui_passkey::{
    WebuiSignInConfig, WebuiSignInMode, detect_passkey_relying_party,
};
use ah_rest_server::webui_session::{SessionLifetimes, WebuiSessionConfig};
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

/// The web session settings of this user's configuration. A configuration that
/// fails to load gives the defaults: no proxy is trusted, which is the safe side.
pub fn configured_webui_session() -> WebuiSessionConfig {
    match crate::config::load_config(None, None, None) {
        Ok(config) => webui_session_from(&config.resolved_json),
        Err(_) => WebuiSessionConfig::default(),
    }
}

/// The web session settings in `resolved`, the resolved configuration.
pub fn webui_session_from(resolved: &Value) -> WebuiSessionConfig {
    let defaults = SessionLifetimes::default();
    let hours = whole_number_in(resolved, "/webui/session-idle-hours", 1, 168);
    let days = whole_number_in(resolved, "/webui/keep-signed-in-days", 1, 400);
    let lifetimes = SessionLifetimes {
        browser_idle: hours.map_or(defaults.browser_idle, |hours| {
            Duration::from_secs(hours * 3600)
        }),
        kept: days.map_or(defaults.kept, |days| Duration::from_secs(days * 86_400)),
    };
    let trusted_proxies = match resolved.pointer("/webui/trusted-proxies") {
        None => Vec::new(),
        Some(Value::Array(entries)) => entries
            .iter()
            .filter_map(|entry| match entry.as_str().map(str::parse::<IpAddr>) {
                Some(Ok(address)) => Some(address),
                _ => {
                    tracing::error!(entry = %entry, "webui.trusted-proxies: not an IP address; ignored");
                    None
                }
            })
            .collect(),
        Some(_) => {
            tracing::error!("webui.trusted-proxies must be a list of IP addresses; no proxy is trusted");
            Vec::new()
        }
    };
    WebuiSessionConfig {
        lifetimes,
        trusted_proxies,
    }
}

/// The whole number at `pointer`, when it is one from `min` to `max`. Absent is
/// `None` quietly; anything else is `None` and logged.
fn whole_number_in(resolved: &Value, pointer: &str, min: u64, max: u64) -> Option<u64> {
    let value = resolved.pointer(pointer)?;
    match value.as_u64() {
        Some(number) if (min..=max).contains(&number) => Some(number),
        _ => {
            tracing::error!(
                key = %pointer.trim_start_matches('/').replace('/', "."),
                value = %value,
                "must be a whole number from {min} to {max}; the default is used"
            );
            None
        }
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

    #[test]
    fn webui_session_lifetimes_from_configuration() {
        let defaults = webui_session_from(&json!({}));
        assert_eq!(defaults, WebuiSessionConfig::default());
        assert_eq!(
            defaults.lifetimes.browser_idle,
            Duration::from_secs(12 * 3600)
        );
        assert_eq!(defaults.lifetimes.kept, Duration::from_secs(30 * 86_400));

        let set = webui_session_from(&json!({"webui": {
            "session-idle-hours": 2,
            "keep-signed-in-days": 400,
            "trusted-proxies": ["127.0.0.1", "::1", "nginx.local"],
        }}));
        assert_eq!(set.lifetimes.browser_idle, Duration::from_secs(2 * 3600));
        assert_eq!(set.lifetimes.kept, Duration::from_secs(400 * 86_400));
        let expected: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()];
        assert_eq!(set.trusted_proxies, expected, "a name is not an address");

        for bad in [json!(0), json!(401), json!(1.5), json!("12"), json!(-1)] {
            let config = webui_session_from(
                &json!({"webui": {"session-idle-hours": bad, "keep-signed-in-days": bad}}),
            );
            assert_eq!(
                config.lifetimes,
                SessionLifetimes::default(),
                "{bad} falls back"
            );
        }
        assert_eq!(
            webui_session_from(&json!({"webui": {"session-idle-hours": 169}}))
                .lifetimes
                .browser_idle,
            Duration::from_secs(12 * 3600),
            "hours stop at a week"
        );
        assert_eq!(
            webui_session_from(&json!({"webui": {"keep-signed-in-days": 401}}))
                .lifetimes
                .kept,
            Duration::from_secs(30 * 86_400)
        );
        assert!(
            webui_session_from(&json!({"webui": {"trusted-proxies": "127.0.0.1"}}))
                .trusted_proxies
                .is_empty()
        );
    }
}
