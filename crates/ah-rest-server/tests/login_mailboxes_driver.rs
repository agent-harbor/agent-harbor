// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound Email M3B: the email-class login driver over the production login
//! mailboxes (`specs/Email-Login-Link-Forwarding.md` § "Production
//! Login-Mailbox Entry Point", "Who Calls What" and the "Login-driver seam";
//! the CM5 broker wiring of Credential-Automation M23).
//!
//! `ah_credentials::drive_email_login` drives the `email` provider class of
//! the hermetic mock provider (`ah-cred-test-server`) through
//! `RestLoginMailChannel` (`ah-cli`) against a real server: it opens a
//! pending login over `/api/v1/login-mailboxes` before it submits the
//! provider's login form, the forwarded login mail reaches the server through
//! the signed inbound message API (real verification, DKIM and dispatch), and
//! the driver takes the link, follows it at the provider and captures the
//! credential the provider mints.
//!
//! # Fakes
//!
//! * **DNS** (`FixtureDns`): as in every inbound test, real DNS would tie the
//!   test to the network and to zones nobody can publish test keys in.
//! * **The provider** is the hermetic mock `ah-cred-test-server`, the
//!   project's offline stand-in for a real login page.
//! * **The user's mail provider** is the wrapper transport below: when the
//!   driver submits the login form, it does what a sender-scoped forwarding
//!   filter does — it posts the DKIM-signed login mail, carrying the mock
//!   provider's verify link, to the login mailbox's address. It also records
//!   whether the pending login was already open at that moment, which is the
//!   ordering the spec requires.

mod inbound_email_support;
mod login_mailboxes_support;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::credentials::email_forwarding::{LoginMailboxClient, RestLoginMailChannel, ServerAuth};
use ah_cred_test_server::{AppState as ProviderState, ServerConfig as ProviderConfig, serve};
use ah_credentials::login_driver::{HttpLoginTransport, LoginTransport, PageDocument};
use ah_credentials::{EmailLoginRequest, drive_email_login};
use ah_local_db::TenantContext;
use inbound_email_support::TestLog;
use login_mailboxes_support::*;
use reqwest::StatusCode;

const KEY: &str = "lm-driver-key-5e7a91";

/// The mail provider's forwarding filter (module documentation, "Fakes").
struct ForwardingMailProvider {
    inner: HttpLoginTransport,
    server: Arc<Replica>,
    owner: Api,
    account: String,
    address: String,
    provider_base: String,
    /// Per submission: whether the pending login was open when it happened.
    submissions: Mutex<Vec<bool>>,
    /// The dispatch outcomes of the forwarded mail.
    forwarded: Arc<Mutex<Vec<String>>>,
    navigations: Mutex<Vec<String>>,
}

impl LoginTransport for ForwardingMailProvider {
    async fn navigate(&self, url: &str) -> ah_credentials::Result<PageDocument> {
        self.navigations.lock().unwrap().push(url.to_string());
        self.inner.navigate(url).await
    }

    async fn submit_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
    ) -> ah_credentials::Result<PageDocument> {
        let open_before = !self.owner.get(&self.account).await.body["pendingLogin"].is_null();
        self.submissions.lock().unwrap().push(open_before);
        let page = self.inner.submit_form(url, form).await?;
        if page.has_testid("verify-link") {
            // The provider "mails" its one-time link; the filter forwards it
            // a moment later, so the driver polls an empty mailbox first.
            let link = format!("{}/email/verify?token=mock-email-token", self.provider_base);
            // The mock provider mails a generic `/email/verify` link, so the
            // mail comes from a sender with no link shape (Claude's sender
            // yields only `/magic-link`).
            let mail = login_mail(NEUTRAL_SENDER, &link);
            let (server, address, forwarded) = (
                Arc::clone(&self.server),
                self.address.clone(),
                Arc::clone(&self.forwarded),
            );
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(700)).await;
                let outcome = server.deliver(&mail, &address).await;
                forwarded.lock().unwrap().push(outcome);
            });
        }
        Ok(page)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_email_login_driver_over_login_mailboxes() {
    let mut log = TestLog::new("email-login-driver-over-login-mailboxes");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "driver-user")],
        )))
        .await,
    );
    let owner = server.api_key(KEY);
    let account = "claude-driver";
    let address = owner.setup_address(account).await;

    let (provider_addr, _provider) = serve(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        ProviderState::new(ProviderConfig::default()),
    )
    .await
    .expect("spawn the mock provider");
    let provider_base = format!("http://{provider_addr}");

    let client =
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client");
    let channel = RestLoginMailChannel::new(client, account);
    let transport = ForwardingMailProvider {
        inner: HttpLoginTransport::new().expect("transport"),
        server: Arc::clone(&server),
        owner: owner.clone(),
        account: account.to_string(),
        address: address.clone(),
        provider_base: provider_base.clone(),
        submissions: Mutex::default(),
        forwarded: Arc::default(),
        navigations: Mutex::default(),
    };
    let request = EmailLoginRequest {
        login_url: format!("{provider_base}/email/login"),
        username: "subscriber@example.test".to_string(),
        profile: "cursor".to_string(),
        ttl: Some(Duration::from_secs(120)),
        poll_interval: Duration::from_millis(200),
    };

    let captured = drive_email_login(&channel, &transport, &request)
        .await
        .expect("the driver completes the email login");
    log.record(format!(
        "submissions (open before?): {:?}; forwarded: {:?}; navigations: {}",
        transport.submissions.lock().unwrap(),
        transport.forwarded.lock().unwrap(),
        transport.navigations.lock().unwrap().len()
    ));

    assert_eq!(
        *transport.submissions.lock().unwrap(),
        [true],
        "the pending login was opened before the form was submitted, once"
    );
    assert_eq!(*transport.forwarded.lock().unwrap(), ["delivered"]);
    assert_eq!(
        *transport.navigations.lock().unwrap(),
        [format!(
            "{provider_base}/email/verify?token=mock-email-token"
        )],
        "the driver followed the forwarded link at the provider"
    );
    assert!(
        captured.access_token.contains("mock-email-token"),
        "the provider minted the credential behind the link"
    );
    assert_eq!(captured.mint_count, Some(1));

    // The take consumed the login: nothing is pending, and the consumption is
    // audited under the owner's tenant.
    assert!(owner.get(account).await.expect(StatusCode::OK).body["pendingLogin"].is_null());
    let consumed = login_audit_rows(&server.db, &TenantContext::default())
        .await
        .iter()
        .filter(|row| audit_key(row).0 == "email_login_link_consumed")
        .count();
    assert_eq!(consumed, 1);

    // A refused submission closes the login it opened: the provider is
    // scripted to fail its login form.
    reqwest::Client::new()
        .post(format!("{provider_base}/api/config"))
        .json(&ProviderConfig {
            failure: true,
            ..ProviderConfig::default()
        })
        .send()
        .await
        .expect("script the provider")
        .error_for_status()
        .expect("provider config accepted");
    let error = drive_email_login(&channel, &transport, &request)
        .await
        .expect_err("the provider refuses the login");
    assert!(error.to_string().contains("refused"), "{error}");
    assert_eq!(transport.submissions.lock().unwrap().len(), 2);
    assert!(
        owner.get(account).await.expect(StatusCode::OK).body["pendingLogin"].is_null(),
        "the driver closed the login it gave up on"
    );
}
