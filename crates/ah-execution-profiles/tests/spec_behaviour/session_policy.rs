// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's repository view and LLM governance (RAR3, `specs/Credentials-Management.md`
//! § "Intersection Over the Remaining Repository Set and History Taint"), the parking of
//! repositories in `<session-root>/.ah-parked/<id>`, and the contraction admission offers
//! for a launch from a named starting point (NSP5), through the public API.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_credentials::config::{
    ConfiguredAccount, DisjointRepoPolicyKind, GovernedRepo, ManagerLlmPolicyConfig,
    RepoLlmPolicyConfig, TriageMode, UpstreamLlmProvider,
};
use ah_execution_profiles::contract::{ContractError, LaunchSettings, resolve_contract};
use ah_execution_profiles::contraction_offer::{
    ContractionOffer, OfferRepository, offer_contraction,
};
use ah_execution_profiles::session_policy::{
    PARKING_DIR, RepoLlmPolicyInputs, SessionRole, park_repository_at, parked_repositories,
    parking_dir, resolve_session_llm_policy,
};

/// The agent software of every launch here.
const AGENT: &str = "claude";

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| item.to_string()).collect()
}

/// A Claude account labelled `name`.
fn claude(name: &str) -> ConfiguredAccount {
    ConfiguredAccount::new(AGENT, name, Some(UpstreamLlmProvider::Anthropic))
}

/// A workspace member whose `[repositories.<id>.llm-policy]`, read at the trusted
/// workspace-file scope, permits only `accounts`.
fn restricted(id: &str, accounts: &[&str]) -> GovernedRepo {
    GovernedRepo::new(id).with_layer(
        ScopeRef::new("workspace-file", ConfigScopeTier::Configured),
        RepoLlmPolicyConfig {
            allowed_accounts: Some(strings(accounts)),
            ..RepoLlmPolicyConfig::default()
        },
    )
}

/// The policy inputs of a fresh implementation session over `members` with nothing
/// parked, and the Claude `accounts` configured in this order.
fn workspace(members: Vec<GovernedRepo>, accounts: &[&str]) -> RepoLlmPolicyInputs {
    RepoLlmPolicyInputs {
        workspace_repositories: members,
        configured_accounts: accounts.iter().copied().map(claude).collect(),
        ..RepoLlmPolicyInputs::default()
    }
}

/// The workspace of the history tests: `app` permits only `company`, `personal-notes`
/// only `personal`, and `docs` restricts nothing.
fn history_session(parked: &[&str], history: &[&str]) -> RepoLlmPolicyInputs {
    RepoLlmPolicyInputs {
        parked: set(parked),
        history_exposed: strings(history),
        ..workspace(
            vec![
                restricted("app", &["company"]),
                restricted("personal-notes", &["personal"]),
                GovernedRepo::new("docs"),
            ],
            &["personal", "company"],
        )
    }
}

/// A Manager launch on a disjoint workspace (`personal-notes` permits only `personal`,
/// `company-api` only `company`) under `[manager_agent.llm-policy]` = `manager`, whose
/// transcript has already seen `history`.
fn manager_session(manager: ManagerLlmPolicyConfig, history: &[&str]) -> RepoLlmPolicyInputs {
    RepoLlmPolicyInputs {
        role: SessionRole::Manager,
        manager_policy: manager,
        history_exposed: strings(history),
        ..workspace(
            vec![
                restricted("personal-notes", &["personal"]),
                restricted("company-api", &["company"]),
            ],
            &["personal", "company"],
        )
    }
}

fn offer_repo(id: &str, depends_on: &[&str]) -> OfferRepository {
    OfferRepository {
        id: id.to_string(),
        depends_on: strings(depends_on),
    }
}

/// The offer over a closure where `web` depends on `api`, both unrestricted, while
/// `billing` and `payroll` permit only `personal`, which no configured account is: the
/// only configured account, `company`, is admissible on `api` and `web` alone.
fn contracted_offer() -> ContractionOffer {
    let closure = [
        offer_repo("web", &["api"]),
        offer_repo("api", &[]),
        offer_repo("billing", &[]),
        offer_repo("payroll", &[]),
    ];
    let inputs = workspace(
        vec![
            GovernedRepo::new("web"),
            GovernedRepo::new("api"),
            restricted("billing", &["personal"]),
            restricted("payroll", &["personal"]),
        ],
        &["company"],
    );
    offer_contraction(&closure, &inputs, Some(AGENT)).expect("a contraction is offered")
}

/// A repository id is one path component: it names `<session-root>/<id>` and
/// `<session-root>/.ah-parked/<id>`, so the empty id, `.`, `..`, the parking directory's
/// own name and an id holding a separator or NUL are refused as invalid input before
/// anything moves, even when the membership path names a member that is present.
///
/// Kills both `||` → `&&` replacements in `session_policy.rs` `check_repository_id`.
#[test]
fn test_session_policy_unsafe_repository_ids_are_refused_before_anything_moves() {
    let root = tempfile::tempdir().expect("a session root");
    let member = root.path().join("member");
    std::fs::create_dir_all(member.join(".git")).expect("a member worktree");
    for id in ["", ".", "..", PARKING_DIR, "a/b", "a\\b", "a\0b"] {
        let error = match park_repository_at(root.path(), id, Path::new("member")) {
            Ok(()) => panic!("{id:?} was accepted as a repository id"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{id:?}: {error}");
        assert!(member.join(".git").exists(), "{id:?} moved the member");
        assert!(
            !parking_dir(root.path()).exists(),
            "{id:?} created the parking directory"
        );
    }
    // The same member parks under a well-formed id.
    park_repository_at(root.path(), "member", Path::new("member"))
        .expect("a well-formed id parks the member");
    assert!(
        !member.exists(),
        "the parked member is no longer at its path"
    );
    assert_eq!(
        parked_repositories(root.path()).expect("the parking directory reads"),
        set(&["member"])
    );
}

/// $\text{GovernedRepos}(S) = \text{RemainingRepos}(S) \cup \text{HistoryExposedRepos}(S)$:
/// a fork whose inherited transcript has seen a repository the view parks is still
/// governed by that repository's policy, and fails closed (`disjoint-repository-llm-policy`,
/// naming it) where a fresh session on the same view is admitted. History over a compatible
/// repository is governed after the remaining repositories, once.
///
/// Kills `session_policy.rs` `dedup` → `vec![]`.
#[test]
fn test_session_policy_inherited_history_keeps_a_parked_repository_governed() {
    let fresh = resolve_session_llm_policy(
        &history_session(&["personal-notes"], &[]),
        None,
        Some(AGENT),
    )
    .expect("a fresh session on the reduced view is admitted");
    assert_eq!(
        fresh.remaining_repositories,
        strings(&["app", "docs"]),
        "{fresh:?}"
    );
    assert_eq!(
        fresh.history_exposed_repositories,
        strings(&["app", "docs"]),
        "{fresh:?}"
    );
    assert_eq!(
        fresh.parked_repositories,
        strings(&["personal-notes"]),
        "{fresh:?}"
    );
    assert_eq!(
        fresh.associated_account.as_deref(),
        Some("company"),
        "{fresh:?}"
    );

    // A fork of a session that read the parked `personal-notes`.
    let refused = resolve_session_llm_policy(
        &history_session(&["personal-notes"], &["personal-notes"]),
        None,
        Some(AGENT),
    )
    .expect_err("the inherited transcript has seen personal-notes");
    match &refused {
        ContractError::DisjointRepositoryLlmPolicy(error) => {
            assert_eq!(
                error.kind,
                DisjointRepoPolicyKind::NoPermittedAccount,
                "{refused}"
            );
            assert_eq!(
                error.restricting_repositories(),
                vec!["app", "personal-notes"],
                "{refused}"
            );
        }
        other => panic!("expected a disjoint-policy refusal, got {other:?}"),
    }
    assert_eq!(
        refused.code(),
        "disjoint-repository-llm-policy",
        "{refused}"
    );

    // History of the parked, unrestricted `docs`, listed twice.
    let compatible = resolve_session_llm_policy(
        &history_session(&["personal-notes", "docs"], &["docs", "docs"]),
        None,
        Some(AGENT),
    )
    .expect("history of an unrestricted repository is compatible");
    assert_eq!(
        compatible.remaining_repositories,
        strings(&["app"]),
        "{compatible:?}"
    );
    assert_eq!(
        compatible.history_exposed_repositories,
        strings(&["app", "docs"]),
        "{compatible:?}"
    );
    assert_eq!(
        compatible.policy.governed_repositories,
        strings(&["app", "docs"]),
        "{compatible:?}"
    );
    assert_eq!(
        compatible.parked_repositories,
        strings(&["personal-notes", "docs"]),
        "{compatible:?}"
    );
    assert_eq!(
        compatible.associated_account.as_deref(),
        Some("company"),
        "{compatible:?}"
    );
}

/// `RAR-AREQ5` case 2: a Manager whose full workspace is disjoint triages from the
/// manifest with every member parked, and its account comes from
/// `[manager_agent.llm-policy]` — but it "must still satisfy any inherited history": the
/// history narrows the accounts the Manager's policy permits, and a history none of them
/// satisfies is `ManagerPolicyPermitsNoAccount`, naming the history.
///
/// Kills `session_policy.rs` deletion of `!` in `manifest_only_triage`, and `dedup` →
/// `vec![]`.
#[test]
fn test_session_policy_manifest_only_manager_still_obeys_inherited_history() {
    let anthropic_only = ManagerLlmPolicyConfig {
        triage_mode: Some(TriageMode::ManifestOnly),
        allowed_providers: Some(strings(&["anthropic"])),
        allowed_accounts: None,
    };
    let fresh = resolve_session_llm_policy(
        &manager_session(anthropic_only.clone(), &[]),
        None,
        Some(AGENT),
    )
    .expect("a fresh Manager triages from the manifest");
    assert!(fresh.manifest_only_triage, "{fresh:?}");
    assert!(
        fresh.policy.allowed_accounts.iter().any(|account| account == "personal"),
        "the Manager's own policy permits personal: {fresh:?}"
    );

    let resumed = resolve_session_llm_policy(
        &manager_session(anthropic_only, &["company-api"]),
        None,
        Some(AGENT),
    )
    .expect("the resumed Manager triages from the manifest");
    assert!(resumed.manifest_only_triage, "{resumed:?}");
    assert!(resumed.remaining_repositories.is_empty(), "{resumed:?}");
    assert_eq!(
        resumed.parked_repositories,
        strings(&["personal-notes", "company-api"]),
        "{resumed:?}"
    );
    assert_eq!(
        resumed.history_exposed_repositories,
        strings(&["company-api"]),
        "{resumed:?}"
    );
    assert_eq!(
        resumed.policy.allowed_accounts,
        strings(&["company"]),
        "{resumed:?}"
    );
    assert_eq!(
        resumed.associated_account.as_deref(),
        Some("company"),
        "{resumed:?}"
    );

    let company_only = ManagerLlmPolicyConfig {
        triage_mode: Some(TriageMode::ManifestOnly),
        allowed_providers: None,
        allowed_accounts: Some(strings(&["company"])),
    };
    let refused = resolve_session_llm_policy(
        &manager_session(company_only, &["personal-notes"]),
        None,
        Some(AGENT),
    )
    .expect_err("the history permits only an account the Manager's policy excludes");
    assert_eq!(
        refused,
        ContractError::ManagerPolicyPermitsNoAccount {
            configured: strings(&["claude:personal", "claude:company"]),
            history_exposed_repositories: strings(&["personal-notes"]),
        },
        "{refused}"
    );
}

/// A parked repository is never restored in place (expansion is a new preparation), and
/// the refusal names a conflict exactly when the expanded governed set would also refuse
/// the session: here when its policy excludes the bound `associated_account`, and not when
/// the expansion keeps that account permitted.
///
/// Kills `session_policy.rs` deletion of `!` in `expansion_conflict`.
#[test]
fn test_session_policy_restore_conflict_only_when_the_bound_account_is_excluded() {
    let contract = resolve_contract(&LaunchSettings {
        repo_llm_policy: Some(RepoLlmPolicyInputs {
            parked: set(&["docs", "legacy"]),
            ..workspace(
                vec![
                    restricted("app", &["alpha", "beta"]),
                    GovernedRepo::new("docs"),
                    restricted("legacy", &["beta"]),
                ],
                &["alpha", "beta"],
            )
        }),
        ..LaunchSettings::default()
    });
    assert_eq!(
        contract.llm_policy_error, None,
        "{:?}",
        contract.diagnostics
    );
    assert_eq!(contract.remaining_repositories, strings(&["app"]));
    assert_eq!(contract.associated_account.as_deref(), Some("alpha"));

    assert_eq!(
        contract.restore_parked_repository_in_place("docs"),
        Err(ContractError::ParkedRepositoryRestoreRejected {
            repository: "docs".to_string(),
            associated_account: Some("alpha".to_string()),
            conflict: None,
        }),
        "docs keeps alpha permitted"
    );
    assert_eq!(
        contract.restore_parked_repository_in_place("legacy"),
        Err(ContractError::ParkedRepositoryRestoreRejected {
            repository: "legacy".to_string(),
            associated_account: Some("alpha".to_string()),
            conflict: Some(Box::new(ContractError::AccountNotPermitted {
                account: "alpha".to_string(),
                permitted: strings(&["claude:beta"]),
                governed_repositories: strings(&["app", "legacy"]),
            })),
        }),
        "legacy permits only beta"
    );
}

/// An offer is full exactly when it removes nothing (`is_full`: "whether the offer keeps
/// the whole closure"): a closure admissible as a whole is offered unchanged, while one
/// admissible only after removing repositories is not full.
///
/// Kills `contraction_offer.rs` `ContractionOffer::is_full` → `true`.
#[test]
fn test_contraction_offer_is_full_only_when_nothing_is_removed() {
    let full = offer_contraction(
        &[offer_repo("web", &["api"]), offer_repo("api", &[])],
        &workspace(
            vec![GovernedRepo::new("web"), GovernedRepo::new("api")],
            &["company"],
        ),
        Some(AGENT),
    )
    .expect("the whole closure is admissible");
    assert!(full.is_full(), "{full:?}");
    assert_eq!(full.remaining, strings(&["api", "web"]), "{full:?}");
    assert_eq!(full.account, None, "{full:?}");

    let contracted = contracted_offer();
    assert_eq!(
        contracted.removed_repositories(),
        strings(&["billing", "payroll"]),
        "{contracted:?}"
    );
    assert!(!contracted.is_full(), "{contracted:?}");
}

/// The contraction record's `reason` is "a summary naming the removed repositories, the
/// kept ones and the account", on one line; each removal reason names the account and the
/// resolver's refusal.
///
/// Kills `contraction_offer.rs` `ContractionOffer::summary` → `"xyzzy".into()`.
#[test]
fn test_contraction_offer_summary_names_removed_kept_and_account() {
    let offer = contracted_offer();
    assert_eq!(offer.remaining, strings(&["api", "web"]), "{offer:?}");
    assert_eq!(
        offer.account.as_deref(),
        Some("claude:company"),
        "{offer:?}"
    );
    let summary = offer.summary();
    for named in ["billing", "payroll", "api", "web", "claude:company"] {
        assert!(
            summary.contains(named),
            "the summary names {named}: {summary}"
        );
    }
    assert!(!summary.contains('\n'), "one line: {summary}");
    for (repository, reason) in &offer.removed {
        assert!(
            reason.contains("claude:company") && reason.contains("disjoint-repository-llm-policy"),
            "{repository}: {reason}"
        );
    }
}

/// "The offer is the largest C(a) the resolver also admits as a whole (ties: the account
/// configured first)": two accounts each admissible on one repository tie, and the offer
/// follows the configured order, whichever account's label sorts first.
///
/// Kills `contraction_offer.rs` `>` → `>=` in `offer_contraction`.
#[test]
fn test_contraction_offer_tie_goes_to_the_account_configured_first() {
    let closure = [offer_repo("home-notes", &[]), offer_repo("work-api", &[])];
    let members = || {
        vec![
            restricted("home-notes", &["home"]),
            restricted("work-api", &["work"]),
        ]
    };

    let work_first = offer_contraction(
        &closure,
        &workspace(members(), &["work", "home"]),
        Some(AGENT),
    )
    .expect("each account is admissible on one repository");
    assert_eq!(
        work_first.account.as_deref(),
        Some("claude:work"),
        "{work_first:?}"
    );
    assert_eq!(
        work_first.remaining,
        strings(&["work-api"]),
        "{work_first:?}"
    );
    assert_eq!(
        work_first.removed_repositories(),
        strings(&["home-notes"]),
        "{work_first:?}"
    );

    let home_first = offer_contraction(
        &closure,
        &workspace(members(), &["home", "work"]),
        Some(AGENT),
    )
    .expect("each account is admissible on one repository");
    assert_eq!(
        home_first.account.as_deref(),
        Some("claude:home"),
        "{home_first:?}"
    );
    assert_eq!(
        home_first.remaining,
        strings(&["home-notes"]),
        "{home_first:?}"
    );
}
