// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Forge webhook merge confirmation for public telemetry badges
//! (`specs/Public-Telemetry-Badges.md` § "Optional Forge Webhook
//! Verification" and the core invariant "Forge Webhooks Confirm Merge State
//! Only").
//!
//! The Agent Harbor GitHub App and GitLab integration already deliver their
//! webhooks to the chat webhook routes ([`crate::handlers::chat_webhook`]):
//! GitHub to the App's single URL `POST /api/v1/chat/github/webhook/{segment}`,
//! GitLab to `POST /api/v1/chat/gitlab/webhook/{install_id}/{secret}`. Their
//! handlers resolve the install and verify the delivery before reading
//! anything else from it: GitHub's App-level `X-Hub-Signature-256`
//! HMAC-SHA256 over the raw body, GitLab's `webhook-signature` HMAC or `X-Gitlab-Token`, each
//! compared in constant time. Only a verified delivery reaches this module.
//!
//! A verified GitHub `pull_request` event with `action = closed` and
//! `pull_request.merged = true`, or a GitLab `merge_request` event with
//! `object_attributes.action = merge`, is reduced to a [`BadgeForgeMerge`]:
//!
//! 1. the payload's repository remotes are canonicalized with the same
//!    [`ah_badge_attribution::identity::canonicalize_remote`] sessions use,
//!    so an SSH and an HTTPS spelling give one `repo_fingerprint`; every
//!    remote the payload names must agree, and the repository must be on the
//!    install's forge host (a self-managed GitLab install's own instance), so
//!    a forge can only speak for its own repositories;
//! 2. the canonical remote is hashed at once and dropped: neither it, the
//!    repository name, the URL nor the request title is stored or logged;
//! 3. the ledger confirms the matching rows
//!    ([`ah_local_db::BadgeLedgerStore::confirm_forge_merge`]) and drops the
//!    affected users' materialized rollups. A merge no Agent Harbor session
//!    recorded matches nothing and inserts nothing.
//!
//! The response never says whether anything matched: the chat handler goes
//! on and answers every verified delivery the same way, so a webhook cannot
//! probe the ledger.
//!
//! **Hosted posture.** The badge relations are class B
//! (`specs/Hosted-Tenant-Isolation.md`): the confirmation runs on
//! [`crate::state::AppState::badge_store_pool`], the badge service's own
//! pool on the real-hosted plane, and the deployment's database elsewhere.

use crate::state::AppState;
use ah_badge_attribution::identity::{RepoIdentity, canonicalize_remote, is_object_id};
use ah_bot_manager::ChatOrgInstall;
use ah_domain_types::telemetry_badge::BadgeForgeMerge;
use ah_local_db::BadgeLedgerStore;
use ah_rest_api_contract::BadgeForgeKind;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::Value;

/// What a verified delivery means for the badge ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgeMergeEvent {
    /// Not a merge: anything but a merged pull/merge request event.
    NotAMerge,
    /// A merge event that cannot be matched: its repository remotes are
    /// missing, disagree, are on another host than the install's forge, or
    /// its number or head commit is malformed. Ignored like an unmatched
    /// merge.
    Unusable(&'static str),
    /// A merge to confirm.
    Merge(BadgeForgeMerge),
}

/// The host whose repositories `install`'s webhooks may speak for: the host
/// of the install's `platform_base_url` (a self-managed GitLab instance, a
/// GitHub Enterprise host), else the public forge's (`github.com`,
/// `gitlab.com`). `None` for an install whose base URL has no host.
pub fn install_forge_host(install: &ChatOrgInstall, forge: BadgeForgeKind) -> Option<String> {
    match install
        .platform_base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        Some(base) => url::Url::parse(base).ok()?.host_str().map(|host| host.to_ascii_lowercase()),
        None => match forge {
            BadgeForgeKind::Github => Some("github.com".to_string()),
            BadgeForgeKind::Gitlab => Some("gitlab.com".to_string()),
            BadgeForgeKind::Gitea | BadgeForgeKind::Other => None,
        },
    }
}

/// The fingerprint of the repository the payload's remotes name, when every
/// remote present canonicalizes to one repository on `forge_host`.
fn repo_fingerprint(remotes: &[Option<&str>], forge_host: &str) -> Result<String, &'static str> {
    let mut canonical: Option<String> = None;
    for remote in remotes.iter().flatten() {
        let Some(form) = canonicalize_remote(remote) else {
            return Err("a repository remote has no canonical form");
        };
        match &canonical {
            Some(seen) if *seen != form => return Err("repository remotes disagree"),
            Some(_) => {}
            None => canonical = Some(form),
        }
    }
    let canonical = canonical.ok_or("no repository remote")?;
    let on_host = canonical.split_once('/').is_some_and(|(host, _)| host == forge_host);
    if !on_host {
        return Err("repository is not on the install's forge host");
    }
    Ok(RepoIdentity::Remote(canonical).repo_fingerprint())
}

/// A request number from a JSON value: a positive integer.
fn request_number(value: Option<&Value>) -> Result<u64, &'static str> {
    value
        .and_then(Value::as_u64)
        .filter(|number| *number > 0)
        .ok_or("no request number")
}

/// A head commit id from a JSON value: 40 or 64 lowercase hex characters.
fn head_commit(value: Option<&Value>) -> Result<String, &'static str> {
    value
        .and_then(Value::as_str)
        .filter(|sha| is_object_id(sha))
        .map(str::to_string)
        .ok_or("no well-formed head commit")
}

/// Read a verified GitHub delivery: `X-GitHub-Event: pull_request` with
/// `action = closed` and `pull_request.merged = true`
/// (<https://docs.github.com/en/webhooks/webhook-events-and-payloads#pull_request>).
/// The repository is the base repository the request was opened against
/// (`repository.clone_url`, `ssh_url`, `html_url`, `git_url`); the merge time
/// is `pull_request.merged_at`, never later than `received_at`.
pub fn github_merge(
    event_type: &str,
    envelope: &Value,
    forge_host: &str,
    received_at: u64,
) -> ForgeMergeEvent {
    let merged = event_type == "pull_request"
        && envelope.get("action").and_then(Value::as_str) == Some("closed")
        && envelope.pointer("/pull_request/merged").and_then(Value::as_bool) == Some(true);
    if !merged {
        return ForgeMergeEvent::NotAMerge;
    }
    let remotes = ["clone_url", "ssh_url", "html_url", "git_url"]
        .map(|key| envelope.pointer(&format!("/repository/{key}")).and_then(Value::as_str));
    let merged_at = envelope
        .pointer("/pull_request/merged_at")
        .and_then(Value::as_str)
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .and_then(|at| u64::try_from(at.timestamp()).ok())
        .map_or(received_at, |at| at.min(received_at));
    merge_event(
        BadgeForgeKind::Github,
        &remotes,
        forge_host,
        request_number(envelope.pointer("/pull_request/number")),
        head_commit(envelope.pointer("/pull_request/head/sha")),
        merged_at,
    )
}

/// Read a verified GitLab delivery: `object_kind = merge_request` with
/// `object_attributes.action = merge`
/// (<https://docs.gitlab.com/user/project/integrations/webhook_events/#merge-request-events>).
/// The repository is the target project (`project.git_http_url`,
/// `git_ssh_url`, `web_url`), the number its `iid`, the head
/// `object_attributes.last_commit.id`. GitLab's payload carries no merge
/// timestamp of its own, so the merge time is `received_at`.
pub fn gitlab_merge(envelope: &Value, forge_host: &str, received_at: u64) -> ForgeMergeEvent {
    let merged = envelope.get("object_kind").and_then(Value::as_str) == Some("merge_request")
        && envelope.pointer("/object_attributes/action").and_then(Value::as_str) == Some("merge");
    if !merged {
        return ForgeMergeEvent::NotAMerge;
    }
    let remotes = ["git_http_url", "git_ssh_url", "web_url"]
        .map(|key| envelope.pointer(&format!("/project/{key}")).and_then(Value::as_str));
    merge_event(
        BadgeForgeKind::Gitlab,
        &remotes,
        forge_host,
        request_number(envelope.pointer("/object_attributes/iid")),
        head_commit(envelope.pointer("/object_attributes/last_commit/id")),
        received_at,
    )
}

fn merge_event(
    forge: BadgeForgeKind,
    remotes: &[Option<&str>],
    forge_host: &str,
    number: Result<u64, &'static str>,
    head: Result<String, &'static str>,
    merged_at: u64,
) -> ForgeMergeEvent {
    let parts = repo_fingerprint(remotes, forge_host)
        .and_then(|fingerprint| Ok((fingerprint, number?, head?)));
    match parts {
        Ok((repo_fingerprint, pr_number, head_sha)) => ForgeMergeEvent::Merge(BadgeForgeMerge {
            repo_fingerprint,
            forge_kind: forge.as_str().to_string(),
            pr_number,
            head_sha,
            merged_at,
        }),
        Err(reason) => ForgeMergeEvent::Unusable(reason),
    }
}

/// Seconds since the Unix epoch.
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Apply a verified delivery of `install` to the badge ledger. Returns a
/// response only when the delivery must be retried (the ledger could not be
/// written): the caller answers every other delivery as it would without
/// this step, so the answer reveals nothing about the ledger.
///
/// Call it after the signature check and before the delivery is recorded as
/// seen, so a delivery the ledger failed on is processed again when the
/// forge redelivers it; a repeat of a processed one changes nothing.
pub async fn apply_verified_delivery(
    state: &AppState,
    install: &ChatOrgInstall,
    forge: BadgeForgeKind,
    event_type: &str,
    body: &[u8],
) -> Option<Response> {
    // GitHub names the event in its `X-GitHub-Event` header; skip the parse
    // for every other event. GitLab's payload `object_kind` is what decides.
    if forge == BadgeForgeKind::Github && event_type != "pull_request" {
        return None;
    }
    let Ok(envelope) = serde_json::from_slice::<Value>(body) else {
        // The chat handler answers a malformed body itself.
        return None;
    };
    let Some(forge_host) = install_forge_host(install, forge) else {
        tracing::warn!(
            install_id = install.id,
            "badge forge webhook: install has no forge host; ignoring merge events"
        );
        return None;
    };
    let received_at = now_secs();
    let event = match forge {
        BadgeForgeKind::Github => github_merge(event_type, &envelope, &forge_host, received_at),
        _ => gitlab_merge(&envelope, &forge_host, received_at),
    };
    let merge = match event {
        ForgeMergeEvent::NotAMerge => return None,
        ForgeMergeEvent::Unusable(reason) => {
            // The reason names no repository: they are fixed strings.
            tracing::info!(
                install_id = install.id,
                forge = forge.as_str(),
                reason,
                "badge forge webhook: merge event ignored"
            );
            return None;
        }
        ForgeMergeEvent::Merge(merge) => merge,
    };
    match BadgeLedgerStore::new(state.badge_store_pool())
        .confirm_forge_merge(&merge)
        .await
    {
        Ok(users) => {
            tracing::info!(
                install_id = install.id,
                forge = forge.as_str(),
                confirmed_users = users.len(),
                "badge forge webhook: merge event applied"
            );
            None
        }
        Err(error) => {
            tracing::warn!(
                install_id = install.id,
                forge = forge.as_str(),
                error = %error,
                "badge forge webhook: ledger write failed; asking the forge to redeliver"
            );
            Some(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    fn github(repository: Value) -> Value {
        json!({
            "action": "closed",
            "number": 42,
            "pull_request": {
                "number": 42,
                "merged": true,
                "merged_at": "2026-11-10T12:00:00Z",
                "head": { "sha": HEAD },
            },
            "repository": repository,
        })
    }

    fn fingerprint(remote: &str) -> String {
        RepoIdentity::Remote(canonicalize_remote(remote).expect("canonical")).repo_fingerprint()
    }

    #[test]
    fn github_ssh_and_https_remotes_give_one_fingerprint() {
        let expected = fingerprint("git@github.com:Acme/Widgets.git");
        for repository in [
            json!({ "clone_url": "https://github.com/Acme/Widgets.git" }),
            json!({ "ssh_url": "git@github.com:Acme/Widgets.git" }),
            json!({
                "clone_url": "https://github.com/acme/widgets.git",
                "ssh_url": "git@github.com:Acme/Widgets.git",
                "html_url": "https://github.com/Acme/Widgets",
                "git_url": "git://github.com/Acme/Widgets.git",
            }),
        ] {
            let ForgeMergeEvent::Merge(merge) = github_merge(
                "pull_request",
                &github(repository.clone()),
                "github.com",
                u64::MAX,
            ) else {
                panic!("a merge: {repository}");
            };
            assert_eq!(merge.repo_fingerprint, expected, "{repository}");
            assert_eq!(merge.forge_kind, "github");
            assert_eq!(merge.pr_number, 42);
            assert_eq!(merge.head_sha, HEAD);
            assert_eq!(merge.merged_at, 1_794_312_000);
        }
    }

    #[test]
    fn github_merge_time_never_passes_the_receipt() {
        let ForgeMergeEvent::Merge(merge) = github_merge(
            "pull_request",
            &github(json!({ "clone_url": "https://github.com/acme/widgets.git" })),
            "github.com",
            1_000,
        ) else {
            panic!("a merge");
        };
        assert_eq!(merge.merged_at, 1_000);
    }

    #[test]
    fn only_merged_requests_are_merges() {
        let repo = json!({ "clone_url": "https://github.com/acme/widgets.git" });
        let mut closed = github(repo.clone());
        closed["pull_request"]["merged"] = json!(false);
        let mut opened = github(repo.clone());
        opened["action"] = json!("opened");
        for (event, envelope) in [
            ("pull_request", closed),
            ("pull_request", opened),
            ("push", github(repo.clone())),
            ("issue_comment", github(repo)),
        ] {
            assert_eq!(
                github_merge(event, &envelope, "github.com", 0),
                ForgeMergeEvent::NotAMerge,
                "{event} {envelope}"
            );
        }
        let gitlab_open = json!({
            "object_kind": "merge_request",
            "object_attributes": { "action": "open", "iid": 3 },
        });
        assert_eq!(
            gitlab_merge(&gitlab_open, "gitlab.com", 0),
            ForgeMergeEvent::NotAMerge
        );
    }

    #[test]
    fn unusable_merges_are_ignored() {
        let cases = [
            (
                json!({
                    "clone_url": "https://github.com/acme/widgets.git",
                    "ssh_url": "git@github.com:acme/other.git",
                }),
                "repository remotes disagree",
            ),
            (json!({}), "no repository remote"),
            (
                json!({ "clone_url": "https://evil.example/acme/widgets.git" }),
                "repository is not on the install's forge host",
            ),
            (
                json!({ "clone_url": "/srv/git/widgets" }),
                "a repository remote has no canonical form",
            ),
        ];
        for (repository, reason) in cases {
            assert_eq!(
                github_merge("pull_request", &github(repository.clone()), "github.com", 0),
                ForgeMergeEvent::Unusable(reason),
                "{repository}"
            );
        }
        let mut bad_head = github(json!({ "clone_url": "https://github.com/acme/widgets.git" }));
        bad_head["pull_request"]["head"]["sha"] = json!("ABCDEF");
        assert_eq!(
            github_merge("pull_request", &bad_head, "github.com", 0),
            ForgeMergeEvent::Unusable("no well-formed head commit")
        );
        let mut no_number = github(json!({ "clone_url": "https://github.com/acme/widgets.git" }));
        no_number["pull_request"]["number"] = json!(0);
        assert_eq!(
            github_merge("pull_request", &no_number, "github.com", 0),
            ForgeMergeEvent::Unusable("no request number")
        );
    }

    #[test]
    fn gitlab_merge_reads_the_target_project_iid_and_last_commit() {
        let envelope = json!({
            "object_kind": "merge_request",
            "event_type": "merge_request",
            "project": {
                "web_url": "https://gitlab.example.org/group/sub/project",
                "git_ssh_url": "git@gitlab.example.org:group/sub/project.git",
                "git_http_url": "https://gitlab.example.org/group/sub/project.git",
            },
            "object_attributes": {
                "iid": 9,
                "action": "merge",
                "state": "merged",
                "last_commit": { "id": HEAD },
            },
        });
        let ForgeMergeEvent::Merge(merge) = gitlab_merge(&envelope, "gitlab.example.org", 77)
        else {
            panic!("a merge");
        };
        assert_eq!(
            merge,
            BadgeForgeMerge {
                repo_fingerprint: fingerprint(
                    "ssh://git@gitlab.example.org:2222/group/sub/project"
                ),
                forge_kind: "gitlab".into(),
                pr_number: 9,
                head_sha: HEAD.into(),
                merged_at: 77,
            }
        );
        assert_eq!(
            gitlab_merge(&envelope, "gitlab.com", 77),
            ForgeMergeEvent::Unusable("repository is not on the install's forge host")
        );
    }

    #[test]
    fn install_forge_host_reads_the_base_url_or_the_public_forge() {
        let install = |base: Option<&str>| ChatOrgInstall {
            id: 1,
            channel_id: "c".into(),
            channel_type: "gitlab".into(),
            platform_org_id: "g".into(),
            platform_base_url: base.map(str::to_string),
            access_token_enc: Vec::new(),
            org_id: "o".into(),
            installed_by_ah_user_id: "u".into(),
            installed_at: String::new(),
            revoked_at: None,
            install_metadata: None,
            enterprise_id: None,
        };
        assert_eq!(
            install_forge_host(&install(None), BadgeForgeKind::Gitlab).as_deref(),
            Some("gitlab.com")
        );
        assert_eq!(
            install_forge_host(&install(None), BadgeForgeKind::Github).as_deref(),
            Some("github.com")
        );
        assert_eq!(
            install_forge_host(
                &install(Some("https://GitLab.Example.org:8443/gitlab")),
                BadgeForgeKind::Gitlab
            )
            .as_deref(),
            Some("gitlab.example.org")
        );
        assert_eq!(
            install_forge_host(&install(Some("not a url")), BadgeForgeKind::Gitlab),
            None
        );
    }
}
