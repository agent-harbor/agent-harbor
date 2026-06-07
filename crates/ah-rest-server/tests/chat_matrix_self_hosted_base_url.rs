// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-network chat matrix — per-tenant self-hosted base URL test.
//!
//! Verifies the deferred spec entry `chat_matrix_self_hosted_base_url`
//! from `specs/Public/GitLab-Channel.milestones.org`.  The scenario:
//! two GitLab installs on two different `platform_base_url` values
//! both receive webhooks; the adapter's outbound `post_note` calls
//! carry the right base URL per install (no cross-contamination).
//!
//! Today this is single-network (GitLab is the only adapter with
//! mandatory per-tenant base URL).  The file is structured to accept
//! more adapters as they land (Plane, Gitea, Zulip, Teams,
//! YouTrack-Server, ADO-Server).

#[allow(dead_code)]
mod chat_matrix;
#[allow(dead_code)]
mod irc_fixtures;
#[allow(dead_code)]
mod matrix_fixtures;

use std::time::Duration;

use ah_bot_manager::MockGitLabApiClient;

use crate::chat_matrix::ChatMatrixAdapter;
use crate::chat_matrix::adapters::gitlab::GitLabMatrixAdapter;
use crate::chat_matrix::scenarios::{fresh_state, poll_until, start_server};

/// `chat_matrix_self_hosted_base_url` — per-tenant base URL routing.
#[tokio::test(flavor = "multi_thread")]
async fn chat_matrix_self_hosted_base_url() {
    let _ = tracing_subscriber::fmt::try_init();

    let adapter = GitLabMatrixAdapter::new();
    assert!(
        adapter.supports_self_hosted_base_url(),
        "GitLab adapter must declare self-hosted base URL support"
    );

    let mut state = fresh_state().await;
    let fixture = adapter
        .setup_two_installs_for_self_hosted(&mut state, "ws-matrix-tenant-a", "ws-matrix-tenant-b")
        .await;
    let (addr, serve) = start_server(state).await;

    // Push a webhook to each install.
    adapter
        .push_invocation_event(addr, &fixture.adapter_a, "@ah-bot tenant A ping")
        .await
        .expect("push tenant A");
    adapter
        .push_invocation_event(addr, &fixture.adapter_b, "@ah-bot tenant B ping")
        .await
        .expect("push tenant B");

    // Wait for both outbound calls to land.
    let mock = fixture
        .adapter_a
        .mock_client
        .clone()
        .downcast::<MockGitLabApiClient>()
        .expect("gitlab mock downcast");
    poll_until(
        "two gitlab post_note calls (one per install)",
        Duration::from_secs(10),
        || {
            let mock = mock.clone();
            async move { mock.outbox().len() >= 2 }
        },
    )
    .await;

    let outbox = mock.outbox();
    let project_a: u64 = fixture
        .adapter_a
        .platform_chat_or_project_id
        .parse()
        .expect("project_id A");
    let project_b: u64 = fixture
        .adapter_b
        .platform_chat_or_project_id
        .parse()
        .expect("project_id B");

    let call_a = outbox
        .iter()
        .find(|c| c.project_id == project_a)
        .expect("post_note for tenant A");
    assert_eq!(
        call_a.base_url, fixture.base_url_a,
        "tenant A's outbound MUST go to tenant A's platform_base_url"
    );

    let call_b = outbox
        .iter()
        .find(|c| c.project_id == project_b)
        .expect("post_note for tenant B");
    assert_eq!(
        call_b.base_url, fixture.base_url_b,
        "tenant B's outbound MUST go to tenant B's platform_base_url"
    );

    serve.abort();
}
