// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A `/bind` refused for want of an aligned DKIM signature is reported where
//! it is safe to report it (`specs/Communication-Channels.md` § "Inbound
//! authentication", "Bound senders"): the server log, with a notice that
//! names the address, the missing signature, the token's minter, and what to
//! do. Nothing is mailed, since the only address to answer is the
//! unauthenticated `From:`.
//!
//! The test reads the server's log, so it installs the process's tracing
//! subscriber itself and lives in its own test binary: a subscriber is
//! global, and the other email test binaries install their own.
//!
//! # Fakes
//!
//! Mailpit is real (it would receive a reply, if one were sent). See
//! `email_relay_support` ("Fakes") for the DNS fixture and the recording
//! agent.

mod email_fixtures;
mod email_relay_support;
mod inbound_email_support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use ah_bot_manager::{
    CHAT_USER_BIND_SCOPE, EMAIL_CHANNEL_TYPE, EmailApiClient, MailpitHttpEmailApiClient,
    StartTokenClaims,
};
use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::email_inbound::{ProductionEmailDispatcher, SingleEmailClientResolver};
use reqwest::StatusCode;

use email_fixtures::MailpitFixture;
use email_relay_support::{
    RecordingAgent, RelayRequest, SENDGRID_SECRET, dkim_resolver_for, memory_config, message,
    seed_relay_install, serve,
};

const BOT_EMAIL: &str = "bot@acme.com";
const VICTIM: &str = "victim@example.com";

/// Everything the server logs, as text.
#[derive(Clone, Default)]
struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl CapturedLog {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// An unsigned `/bind` from an address carrying a valid token minted by
/// `user-mallory` binds nobody and is answered nothing; the server logs a
/// notice naming the address, the missing aligned signature, the token's
/// minter (whose token is now spent) and the remedy.
///
/// Falsifying mutations in `ProductionEmailDispatcher::handle_command`: the
/// refusal through `drop_unauthenticated` (no notice) — the log has no
/// notice; the token left unconsumed — the notice says it "was not valid"
/// instead of naming its minter; no gate on `Bind` — the victim is bound.
#[tokio::test(flavor = "multi_thread")]
async fn email_refused_bind_is_logged_with_an_actionable_notice() {
    let log = CapturedLog::default();
    let writer = log.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    )
    .expect("this test binary installs the only subscriber");

    let mailpit = MailpitFixture::start().await;
    let config = memory_config();
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_relay_install(
        &state,
        DEFAULT_TENANT_ID,
        BOT_EMAIL,
        (mailpit.smtp_host.as_str(), mailpit.smtp_port),
        serde_json::json!({
            "relay_provider": "sendgrid",
            "webhook_secret": "wh-notice",
            "relay_signing_secret": SENDGRID_SECRET,
        }),
    )
    .await;
    let now = chrono::Utc::now().timestamp();
    let token = state
        .start_token_signer
        .sign(&StartTokenClaims {
            network: "email".to_string(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            ah_user_id: "user-mallory".to_string(),
            scope: CHAT_USER_BIND_SCOPE.to_string(),
            exp: now + 600,
            iat: now,
            jti: ah_bot_manager::fresh_jti(),
            bot_channel_id: None,
            workspace_id: None,
        })
        .expect("sign bind token");
    let agent = Arc::new(RecordingAgent::default());
    state.email_dispatcher = Some(ProductionEmailDispatcher::new(
        agent.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone(),
        state.chat_bindings.clone(),
        state.chat_project_bindings.clone(),
        state.chat_org_installs.clone(),
    ));
    let client: Arc<dyn EmailApiClient> = Arc::new(MailpitHttpEmailApiClient::new(
        mailpit.http_api.clone(),
        dkim_resolver_for(&["example.com"]),
    ));
    state.email_api_per_row = Some(Arc::new(SingleEmailClientResolver { client }));
    let addr = serve(config, state.clone()).await;

    let bind = message(VICTIM, BOT_EMAIL, &format!("/bind {token}"), "bind me");
    assert_eq!(
        RelayRequest::sendgrid(SENDGRID_SECRET, bind.as_bytes())
            .post(addr, "wh-notice")
            .await,
        StatusCode::OK
    );

    assert!(
        state
            .chat_bindings
            .get_active(EMAIL_CHANNEL_TYPE, VICTIM)
            .await
            .expect("binding lookup")
            .is_none(),
        "the unsigned /bind binds nobody"
    );
    let text = log.text();
    for expected in [
        "refused /bind for victim@example.com: binding an address by email needs a DKIM \
         signature aligned with example.com that covers the whole message, and this \
         message's verdict is unsigned;",
        "its token, minted by AH user user-mallory, is now spent.",
        "To bind it, enable DKIM signing for example.com at its mail provider",
    ] {
        assert!(
            text.contains(expected),
            "the log says {expected:?}:\n{text}"
        );
    }
    assert!(!text.contains(&token), "the log never carries the token");
    let outbox = reqwest::get(format!("{}/api/v1/messages?limit=200", mailpit.http_api))
        .await
        .expect("list Mailpit messages")
        .text()
        .await
        .expect("Mailpit messages");
    assert!(
        !outbox.contains(VICTIM),
        "nothing is mailed to the unauthenticated sender"
    );
}
