// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The viewing heartbeat a surface sends while it shows a session
//! (`specs/REST-Service/API.md` § Viewing heartbeat; `specs/Manager-Agent.md`
//! § The evaluation scheduler, "What holds an item: viewer heartbeats"):
//! `PUT /api/v1/sessions/{id}/viewing` at once and every
//! [`VIEWING_HEARTBEAT_INTERVAL`] after, so the Manager does not decide the
//! session's waiting item while the operator looks at it. The server holds
//! the item for 60 s after the last heartbeat, so two lost in a row do not
//! release it, and a surface that goes away releases it without a goodbye.
//!
//! `ah session attach` sends it for as long as the terminal is attached; a
//! detached terminal sends none.

use std::time::Duration;

/// How often a surface showing a session sends its heartbeat (operator
/// decision, 2026-11-11: every 20 s, against the server's 60 s hold).
pub const VIEWING_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);

/// Keeps a session's viewing heartbeat going; dropping it stops it.
#[derive(Debug)]
pub struct ViewingHeartbeat {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ViewingHeartbeat {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Send `session_id`'s viewing heartbeat through `client` now and every
/// `interval` until the returned guard is dropped.
///
/// A heartbeat is advisory: a failed one is logged at debug level and the
/// next one tries again, and nothing about the attach depends on it. A server
/// that predates the endpoint answers 404 to every heartbeat, which costs one
/// request per interval.
pub fn spawn_viewing_heartbeat(
    client: ah_rest_client::RestClient,
    session_id: &str,
    interval: Duration,
) -> ViewingHeartbeat {
    let session_id = session_id.to_string();
    let task = tokio::spawn(async move {
        let mut ticks = tokio::time::interval(interval);
        // A beat delayed (a suspended laptop) is sent once, not as a burst.
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            // A request that hangs must not hold back the next beat: the
            // client bounds only the connect.
            match tokio::time::timeout(interval, client.put_session_viewing(&session_id)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::debug!(%error, session_id, "viewing heartbeat not delivered");
                }
                Err(_) => tracing::debug!(session_id, "viewing heartbeat timed out"),
            }
        }
    });
    ViewingHeartbeat { task }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The surface's half of the contract, against a stand-in server that
    /// only counts requests (the server's half is
    /// `crates/ah-rest-server/tests/evaluation_scheduler_rest.rs`): a PUT to
    /// the session's `viewing` path at once and then every interval, with no
    /// body, and none once the guard is dropped.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/REST-Service/API.md#viewing-heartbeat
    #[tokio::test]
    async fn test_viewing_heartbeat_beats_until_dropped() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/sessions/s-1/viewing"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let client = ah_rest_client::RestClient::from_url(
            &server.uri(),
            ah_rest_client::AuthConfig::default(),
        )
        .expect("client");

        // Polled, not slept: on a loaded host the first beats may be slow,
        // and the assertions wait for what they need with a generous bound.
        let interval = Duration::from_millis(100);
        let heartbeat = spawn_viewing_heartbeat(client, "s-1", interval);
        let count = || async { server.received_requests().await.expect("recorded").len() };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while count().await < 3 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "one at once and one per interval: {} sent in 10 s",
                count().await
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(heartbeat);
        let sent = server.received_requests().await.expect("recorded");
        assert!(
            sent.iter().all(|request| request.method.as_str() == "PUT"
                && request.url.path() == "/api/v1/sessions/s-1/viewing"
                && request.body.is_empty()),
            "PUT …/viewing with no body: {sent:?}"
        );

        // A request already on the wire when the guard dropped may still
        // land; after that, nothing more comes.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let settled = count().await;
        tokio::time::sleep(interval * 5).await;
        assert_eq!(count().await, settled, "none once dropped");
    }
}
