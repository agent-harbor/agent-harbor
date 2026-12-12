// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account-centric repository policy: the compiler
//! (`specs/Fleet-Account-Repo-Policy.md`, milestone FP1).
//!
//! An account policy `P(X)` ([`AccountRepoPolicy`], stored per account in
//! `[credentials.account-policy]`) states where account `X` may see code. This
//! module turns the policies of every configuration layer, together with a
//! repository's **trusted** attributes ([`RepoMatchSubject`], built by
//! `crate::config` from trusted scopes only, INV-2), into the repository's
//! **denied set** (PROPOSAL P2): the accounts that must not see it, each with
//! the reason and the layer that excluded it.
//!
//! Semantics (spec §"Semantics", the single source of truth):
//!
//! * the dimensions of one policy AND together; an omitted dimension is
//!   unrestricted;
//! * an unclassified repository fails any set `allowed-classifications`
//!   (deny-elsewhere includes unclassified, INV-4) and is reported as
//!   [`ExclusionReason::RepoUnclassified`], never silently;
//! * layers compose by **union of denials**, so no layer can lift what another
//!   denies, and an in-tree layer can only add denials;
//! * attributes compare exactly as RAR's `rule_matches` compares them:
//!   `classification`, `tags` and repository ids exactly, `organization`
//!   without regard to ASCII case.
//!
//! The compiler never admits an account: it only removes candidates
//! ([`filter_candidates`]). INV-1 (never widens) therefore holds by
//! construction, and a property test guards it.
//!
//! Pure: no I/O, no clock. Loading the layers (FP3/FP4) and the
//! classification derivation (FP2) are separate milestones.

use ah_config_types::account_policy::{AccountPolicyTable, AccountRepoPolicy};
use ah_config_types::policy_floor::ScopeRef;
use serde::Serialize;

use crate::routing::{ConfiguredAccount, RepoMatchSubject};

/// Why an account policy excludes a repository. The codes follow the reason
/// vocabulary `ah credentials status` and the dashboard show (INV-4: an
/// exclusion is never silent).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExclusionReason {
    /// The repository has no trusted classification, and the policy sets
    /// `allowed-classifications`.
    RepoUnclassified,
    /// The repository's classification is not in `allowed-classifications`.
    ClassificationNotAllowed,
    /// The repository's organization is unknown or not in
    /// `allowed-organizations`.
    OrganizationNotAllowed,
    /// The repository carries none of `allowed-tags`.
    TagNotAllowed,
    /// The repository is not in `allowed-repos`.
    RepoNotAllowed,
    /// The repository is in `denied-repos`.
    RepoDenied,
}

impl ExclusionReason {
    /// The stable reason code (`repo_unclassified`, …).
    pub fn code(self) -> &'static str {
        match self {
            ExclusionReason::RepoUnclassified => "repo_unclassified",
            ExclusionReason::ClassificationNotAllowed => "classification_not_allowed",
            ExclusionReason::OrganizationNotAllowed => "organization_not_allowed",
            ExclusionReason::TagNotAllowed => "tag_not_allowed",
            ExclusionReason::RepoNotAllowed => "repo_not_allowed",
            ExclusionReason::RepoDenied => "repo_denied",
        }
    }
}

/// Whether one policy admits the repository `subject`, or the first reason it
/// does not. An explicit `denied-repos` entry is checked first, so its reason
/// wins over a dimension that would also exclude.
pub fn policy_admits(
    policy: &AccountRepoPolicy,
    subject: &RepoMatchSubject,
) -> Result<(), ExclusionReason> {
    if policy
        .denied_repos
        .as_ref()
        .is_some_and(|repos| repos.iter().any(|repo| repo == &subject.repo_id))
    {
        return Err(ExclusionReason::RepoDenied);
    }
    if let Some(allowed) = &policy.allowed_classifications {
        match subject.classification.as_deref() {
            None => return Err(ExclusionReason::RepoUnclassified),
            Some(class) if !allowed.iter().any(|value| value == class) => {
                return Err(ExclusionReason::ClassificationNotAllowed);
            }
            Some(_) => {}
        }
    }
    if let Some(allowed) = &policy.allowed_organizations {
        let admitted = subject
            .organization
            .as_deref()
            .is_some_and(|org| allowed.iter().any(|value| org.eq_ignore_ascii_case(value)));
        if !admitted {
            return Err(ExclusionReason::OrganizationNotAllowed);
        }
    }
    if let Some(allowed) = &policy.allowed_tags {
        if !subject.tags.iter().any(|tag| allowed.contains(tag)) {
            return Err(ExclusionReason::TagNotAllowed);
        }
    }
    if let Some(allowed) = &policy.allowed_repos {
        if !allowed.iter().any(|repo| repo == &subject.repo_id) {
            return Err(ExclusionReason::RepoNotAllowed);
        }
    }
    Ok(())
}

/// One configuration layer's account policies, with the scope they came from.
#[derive(Clone, Debug)]
pub struct AccountPolicyLayer {
    /// The layer (`db-org`, `user`, `repo`, …) and its trust tier.
    pub scope: ScopeRef,
    /// `[credentials.account-policy]` of that layer.
    pub policies: AccountPolicyTable,
}

/// An account token denied a repository, with why and by which layer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountDenial {
    /// The policy's account token (`work`, `claude:work`).
    pub token: String,
    /// Why the policy excludes the repository.
    pub reason: ExclusionReason,
    /// The layer whose policy excluded it.
    pub scope: ScopeRef,
}

/// The repository's denied set (PROPOSAL P2): every account token some layer's
/// policy excludes `subject` for, in layer order, then token order. A token is
/// listed once per excluding layer, so `resolve --explain` can show every
/// layer that excludes it. An account without a policy is never listed: it
/// behaves exactly as without this feature.
pub fn denied_accounts(
    layers: &[AccountPolicyLayer],
    subject: &RepoMatchSubject,
) -> Vec<AccountDenial> {
    layers
        .iter()
        .flat_map(|layer| {
            layer.policies.iter().filter_map(|(token, policy)| {
                policy_admits(policy, subject).err().map(|reason| AccountDenial {
                    token: token.trim().to_string(),
                    reason,
                    scope: layer.scope.clone(),
                })
            })
        })
        .collect()
}

/// The first denial in `denials` that names `account` (a bare label names that
/// label under every agent; `agent:label` only that agent's account, the
/// `allowed-accounts` grammar). Any name the account answers to counts
/// ([`ConfiguredAccount::matches_token`]), so a denial written for an account
/// that was later merged into another keeps denying the account it became
/// (Q82 rule 5). A single account's view knows only its own merge record;
/// [`filter_candidates`] resolves a whole candidate list first.
pub fn denial_for<'a>(
    denials: &'a [AccountDenial],
    account: &ConfiguredAccount,
) -> Option<&'a AccountDenial> {
    denials.iter().find(|denial| account.matches_token(&denial.token))
}

/// Stage 2 of the admission pipeline (spec §"Interaction with the admission
/// pipeline"): split `candidates` into the ones no denial names, in their
/// original order, and the excluded ones with their denial. Nothing is ever
/// added, so the admitted list is a subset of `candidates` (INV-1).
///
/// The candidates are first resolved across their merges
/// ([`crate::routing::resolve_merged_accounts`]): on a device that holds a
/// merged-away account's credential, its entry and the target's are one
/// account, and a denial of either name excludes both.
pub fn filter_candidates(
    candidates: Vec<ConfiguredAccount>,
    denials: &[AccountDenial],
) -> (
    Vec<ConfiguredAccount>,
    Vec<(ConfiguredAccount, AccountDenial)>,
) {
    let candidates = crate::routing::resolve_merged_accounts(&candidates);
    let mut admitted = Vec::new();
    let mut excluded = Vec::new();
    for account in candidates {
        match denial_for(denials, &account) {
            Some(denial) => {
                let denial = denial.clone();
                excluded.push((account, denial));
            }
            None => admitted.push(account),
        }
    }
    (admitted, excluded)
}

/// The account-policy layers of configuration documents, lowest precedence
/// first, each with its scope: `[credentials.account-policy]` of every
/// layer that has one (FP3). A malformed table fails with the layer named,
/// as `AccountPolicyResolution::from_layers` does, so a broken layer never
/// silently contributes no restriction.
pub fn layers_from_documents<'a>(
    documents: impl IntoIterator<Item = (ScopeRef, &'a serde_json::Value)>,
) -> Result<Vec<AccountPolicyLayer>, String> {
    let [credentials, table] = ah_config_types::account_policy::ACCOUNT_POLICY_PATH;
    let mut layers = Vec::new();
    for (scope, document) in documents {
        let Some(value) = document.get(credentials).and_then(|section| section.get(table)) else {
            continue;
        };
        let policies: AccountPolicyTable = serde_json::from_value(value.clone())
            .map_err(|error| format!("{scope}: [credentials.account-policy]: {error}"))?;
        layers.push(AccountPolicyLayer { scope, policies });
    }
    Ok(layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::policy_floor::ConfigScopeTier;
    use proptest::prelude::*;

    fn strings(values: &[&str]) -> Option<Vec<String>> {
        Some(values.iter().map(|value| value.to_string()).collect())
    }

    fn repo(id: &str, class: Option<&str>, org: Option<&str>, tags: &[&str]) -> RepoMatchSubject {
        RepoMatchSubject {
            repo_id: id.to_string(),
            remote_url: None,
            path: None,
            classification: class.map(str::to_string),
            organization: org.map(str::to_string),
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
        }
    }

    fn layer(
        tag: &str,
        tier: ConfigScopeTier,
        policies: &[(&str, AccountRepoPolicy)],
    ) -> AccountPolicyLayer {
        AccountPolicyLayer {
            scope: ScopeRef::new(tag, tier),
            policies: policies
                .iter()
                .map(|(token, policy)| (token.to_string(), policy.clone()))
                .collect(),
        }
    }

    fn only(classes: &[&str]) -> AccountRepoPolicy {
        AccountRepoPolicy {
            allowed_classifications: strings(classes),
            ..Default::default()
        }
    }

    fn account(agent: &str, name: &str) -> ConfiguredAccount {
        ConfiguredAccount::new(agent, name, None)
    }

    fn names(accounts: &[ConfiguredAccount]) -> Vec<String> {
        accounts.iter().map(ConfiguredAccount::qualified).collect()
    }

    /// The operator's worked case: `work` only in open-source is admitted in
    /// an open-source repository and excluded, with a reason, in a
    /// proprietary, a personal and an unclassified one; another account is
    /// untouched everywhere.
    #[test]
    fn deny_elsewhere_excludes_every_other_class_and_unclassified() {
        let layers = [layer(
            "db-org",
            ConfigScopeTier::Configured,
            &[("work", only(&["open-source"]))],
        )];
        let candidates = vec![account("claude", "work"), account("claude", "personal")];
        for (subject, expected) in [
            (repo("oss", Some("open-source"), None, &[]), None),
            (
                repo("corp", Some("proprietary"), None, &[]),
                Some(ExclusionReason::ClassificationNotAllowed),
            ),
            (
                repo("home", Some("personal"), None, &[]),
                Some(ExclusionReason::ClassificationNotAllowed),
            ),
            (
                repo("new", None, None, &[]),
                Some(ExclusionReason::RepoUnclassified),
            ),
        ] {
            let denials = denied_accounts(&layers, &subject);
            let (admitted, excluded) = filter_candidates(candidates.clone(), &denials);
            assert!(
                names(&admitted).contains(&"claude:personal".to_string()),
                "{}: an account without a policy is untouched",
                subject.repo_id
            );
            assert_eq!(
                excluded.first().map(|(_, denial)| denial.reason),
                expected,
                "{}",
                subject.repo_id
            );
            if let Some((excluded_account, denial)) = excluded.first() {
                assert_eq!(excluded_account.name, "work");
                assert_eq!(denial.scope.tag, "db-org");
            }
        }
        assert_eq!(
            ExclusionReason::RepoUnclassified.code(),
            "repo_unclassified"
        );
    }

    #[test]
    fn dimensions_and_together_and_compare_like_rar() {
        let policy = AccountRepoPolicy {
            allowed_classifications: strings(&["open-source"]),
            allowed_organizations: strings(&["Acme"]),
            allowed_tags: strings(&["fleet"]),
            ..Default::default()
        };
        // Organization without regard to case, tags by membership.
        assert_eq!(
            policy_admits(
                &policy,
                &repo("r", Some("open-source"), Some("acme"), &["x", "fleet"])
            ),
            Ok(())
        );
        assert_eq!(
            policy_admits(
                &policy,
                &repo("r", Some("open-source"), Some("other"), &["fleet"])
            ),
            Err(ExclusionReason::OrganizationNotAllowed)
        );
        assert_eq!(
            policy_admits(&policy, &repo("r", Some("open-source"), None, &["fleet"])),
            Err(ExclusionReason::OrganizationNotAllowed),
            "an unknown organization fails a set organization dimension"
        );
        assert_eq!(
            policy_admits(
                &policy,
                &repo("r", Some("open-source"), Some("acme"), &["x"])
            ),
            Err(ExclusionReason::TagNotAllowed)
        );
        // Classification compares exactly, as RAR does: a different spelling
        // matches nothing and so excludes (fails closed).
        assert_eq!(
            policy_admits(
                &only(&["Open-Source"]),
                &repo("r", Some("open-source"), None, &[])
            ),
            Err(ExclusionReason::ClassificationNotAllowed)
        );
    }

    #[test]
    fn explicit_repo_lists_and_deny_wins() {
        let policy = AccountRepoPolicy {
            allowed_repos: strings(&["a", "b"]),
            denied_repos: strings(&["b"]),
            ..Default::default()
        };
        assert_eq!(policy_admits(&policy, &repo("a", None, None, &[])), Ok(()));
        assert_eq!(
            policy_admits(&policy, &repo("b", None, None, &[])),
            Err(ExclusionReason::RepoDenied),
            "a denied repository is denied even when allowed"
        );
        assert_eq!(
            policy_admits(&policy, &repo("c", None, None, &[])),
            Err(ExclusionReason::RepoNotAllowed)
        );
        assert_eq!(
            policy_admits(&AccountRepoPolicy::default(), &repo("c", None, None, &[])),
            Ok(()),
            "an empty policy excludes nothing, not even an unclassified repository"
        );
    }

    /// Layers compose by union of denials: an outer layer's deny survives an
    /// inner layer that would admit, and an in-tree (untrusted) layer can add
    /// a deny but not lift one.
    #[test]
    fn layers_union_their_denials_and_in_tree_only_narrows() {
        let subject = repo("oss", Some("open-source"), None, &[]);
        let org = layer(
            "db-org",
            ConfigScopeTier::Configured,
            &[("work", only(&["personal"]))],
        );
        let in_tree_permissive = layer(
            "repo",
            ConfigScopeTier::Untrusted,
            &[("work", only(&["open-source", "personal"]))],
        );
        let denials = denied_accounts(&[org.clone(), in_tree_permissive], &subject);
        assert_eq!(denials.len(), 1, "{denials:?}");
        assert_eq!(denials[0].scope.tag, "db-org");

        let in_tree_narrowing = layer(
            "repo",
            ConfigScopeTier::Untrusted,
            &[("helper", only(&["proprietary"]))],
        );
        let denials = denied_accounts(&[org, in_tree_narrowing], &subject);
        let tokens: Vec<&str> = denials.iter().map(|denial| denial.token.as_str()).collect();
        assert_eq!(tokens, ["work", "helper"], "both layers' denials apply");
    }

    /// A bare label denies that label under every agent; an agent-qualified
    /// token only that agent's account (the `allowed-accounts` grammar).
    #[test]
    fn tokens_follow_the_allowed_accounts_grammar() {
        let subject = repo("corp", Some("proprietary"), None, &[]);
        let qualified = [layer(
            "db-org",
            ConfigScopeTier::Configured,
            &[("grok:gmail", only(&["open-source"]))],
        )];
        let candidates = vec![account("grok", "gmail"), account("cursor", "gmail")];
        let (admitted, excluded) =
            filter_candidates(candidates.clone(), &denied_accounts(&qualified, &subject));
        assert_eq!(names(&admitted), ["cursor:gmail"]);
        assert_eq!(excluded.len(), 1);

        let bare = [layer(
            "db-org",
            ConfigScopeTier::Configured,
            &[("gmail", only(&["open-source"]))],
        )];
        let (admitted, _) = filter_candidates(candidates, &denied_accounts(&bare, &subject));
        assert!(
            admitted.is_empty(),
            "a bare label names every agent's account"
        );
    }

    // ------------------------------------------------------------------
    // Property tests (INV-1 and the semantics oracle)
    // ------------------------------------------------------------------

    const CLASSES: &[&str] = &["open-source", "personal", "proprietary", "Open-Source"];
    const LABELS: &[&str] = &["work", "personal", "gmail", "kimi"];
    const AGENTS: &[&str] = &["claude", "grok", "opencode"];

    fn subset(pool: &'static [&'static str]) -> impl Strategy<Value = Option<Vec<String>>> {
        prop::option::of(prop::sample::subsequence(pool.to_vec(), 0..=pool.len()))
            .prop_map(|values| values.map(|v| v.into_iter().map(str::to_string).collect()))
    }

    fn arb_policy() -> impl Strategy<Value = AccountRepoPolicy> {
        (
            subset(CLASSES),
            subset(&["acme", "ACME", "other"]),
            subset(&["fleet", "x"]),
            subset(&["a", "b"]),
            subset(&["a", "b"]),
        )
            .prop_map(|(classes, orgs, tags, allowed, denied)| AccountRepoPolicy {
                allowed_classifications: classes,
                allowed_organizations: orgs,
                allowed_tags: tags,
                allowed_repos: allowed,
                denied_repos: denied,
            })
    }

    fn arb_layer() -> impl Strategy<Value = AccountPolicyLayer> {
        let token = (
            prop::option::of(prop::sample::select(AGENTS)),
            prop::sample::select(LABELS),
        )
            .prop_map(|(agent, label)| match agent {
                Some(agent) => format!("{agent}:{label}"),
                None => label.to_string(),
            });
        (
            prop::sample::select(vec![
                ConfigScopeTier::Configured,
                ConfigScopeTier::Untrusted,
            ]),
            prop::collection::btree_map(token, arb_policy(), 0..4),
        )
            .prop_map(|(tier, policies)| AccountPolicyLayer {
                scope: ScopeRef::new("layer", tier),
                policies,
            })
    }

    fn arb_subject() -> impl Strategy<Value = RepoMatchSubject> {
        (
            prop::sample::select(vec!["a", "b", "c"]),
            prop::option::of(prop::sample::select(CLASSES)),
            prop::option::of(prop::sample::select(vec!["acme", "Acme", "other"])),
            prop::sample::subsequence(vec!["fleet", "x", "y"], 0..=3),
        )
            .prop_map(|(id, class, org, tags)| repo(id, class, org, &tags))
    }

    fn arb_candidates() -> impl Strategy<Value = Vec<ConfiguredAccount>> {
        prop::collection::vec(
            (prop::sample::select(AGENTS), prop::sample::select(LABELS))
                .prop_map(|(agent, label)| account(agent, label)),
            0..6,
        )
    }

    /// The operator's first policy (`specs/Fleet-Account-Repo-Policy.md`
    /// §"Concrete first policy", acceptance case): every Grok account (gmail
    /// SuperGrok Heavy, metacraft X Premium+, schellingpoint) and the three
    /// Chinese coding-plan accounts (MiniMax, Kimi, Z.ai GLM) restricted to
    /// `classification = open-source`, authored once at the org layer. Each
    /// is selectable only in an open-source repository and excluded, with
    /// its reason, from personal, proprietary and unclassified ones; other
    /// accounts are untouched; metacraft's universal-X subscription restricts
    /// its Cursor surface too, because the bare label names both agents'
    /// accounts. Classification is the trusted attribute here; deriving it
    /// from public remote visibility is FP2.
    #[test]
    fn acceptance_grok_and_chinese_coding_plans_are_open_source_only() {
        let org = serde_json::json!({"credentials": {"account-policy": {
            "gmail": {"allowed-classifications": ["open-source"]},
            "metacraft": {"allowed-classifications": ["open-source"]},
            "schellingpoint": {"allowed-classifications": ["open-source"]},
            "minimax": {"allowed-classifications": ["open-source"]},
            "kimi": {"allowed-classifications": ["open-source"]},
            "zai": {"allowed-classifications": ["open-source"]}
        }}});
        let user = serde_json::json!({});
        let layers = layers_from_documents([
            (ScopeRef::new("db-org", ConfigScopeTier::Configured), &org),
            (ScopeRef::new("user", ConfigScopeTier::Configured), &user),
        ])
        .expect("layers");
        assert_eq!(layers.len(), 1, "only the org layer holds a policy");

        let restricted = [
            account("grok", "gmail"),
            account("grok", "metacraft"),
            account("cursor", "metacraft"),
            account("grok", "schellingpoint"),
            account("opencode", "minimax"),
            account("opencode", "kimi"),
            account("opencode", "zai"),
        ];
        let others = [account("claude", "work"), account("codex", "personal")];
        let candidates: Vec<ConfiguredAccount> =
            restricted.iter().chain(others.iter()).cloned().collect();

        let open_source = repo("github.com/acme/oss", Some("open-source"), None, &[]);
        let (admitted, excluded) =
            filter_candidates(candidates.clone(), &denied_accounts(&layers, &open_source));
        assert_eq!(
            admitted, candidates,
            "every account is selectable in open source"
        );
        assert!(excluded.is_empty());

        for (subject, reason) in [
            (
                repo("github.com/me/home", Some("personal"), None, &[]),
                ExclusionReason::ClassificationNotAllowed,
            ),
            (
                repo("github.com/corp/app", Some("proprietary"), None, &[]),
                ExclusionReason::ClassificationNotAllowed,
            ),
            (
                repo("git.internal/new", None, None, &[]),
                ExclusionReason::RepoUnclassified,
            ),
        ] {
            let (admitted, excluded) =
                filter_candidates(candidates.clone(), &denied_accounts(&layers, &subject));
            assert_eq!(
                admitted,
                others.to_vec(),
                "{}: only the others remain",
                subject.repo_id
            );
            assert_eq!(excluded.len(), restricted.len(), "{}", subject.repo_id);
            for (account, denial) in &excluded {
                assert!(restricted.contains(account), "{}", account.qualified());
                assert_eq!(
                    denial.reason,
                    reason,
                    "{} in {}",
                    account.qualified(),
                    subject.repo_id
                );
                assert_eq!(
                    denial.scope.tag, "db-org",
                    "authored once, at the org layer"
                );
            }
        }
    }

    /// FP3: the org restriction survives a permissive user layer and an
    /// in-tree layer that try to lift it; they can only add restrictions.
    #[test]
    fn acceptance_policy_cannot_be_lifted_by_a_higher_layer() {
        let org = serde_json::json!({"credentials": {"account-policy": {
            "kimi": {"allowed-classifications": ["open-source"]}
        }}});
        let user = serde_json::json!({"credentials": {"account-policy": {
            "kimi": {"allowed-classifications": ["open-source", "personal", "proprietary"]}
        }}});
        let in_tree = serde_json::json!({"credentials": {"account-policy": {
            "kimi": {"allowed-classifications": ["proprietary"]}
        }}});
        let layers = layers_from_documents([
            (ScopeRef::new("db-org", ConfigScopeTier::Configured), &org),
            (ScopeRef::new("user", ConfigScopeTier::Configured), &user),
            (ScopeRef::new("repo", ConfigScopeTier::Untrusted), &in_tree),
        ])
        .expect("layers");
        let kimi = vec![account("opencode", "kimi")];
        let proprietary = repo("corp", Some("proprietary"), None, &[]);
        let (admitted, excluded) =
            filter_candidates(kimi.clone(), &denied_accounts(&layers, &proprietary));
        assert!(admitted.is_empty(), "the org's restriction stands");
        assert_eq!(excluded[0].1.scope.tag, "db-org");
        // And the in-tree layer narrows the open-source admission away too.
        let oss = repo("oss", Some("open-source"), None, &[]);
        let (admitted, excluded) = filter_candidates(kimi, &denied_accounts(&layers, &oss));
        assert!(admitted.is_empty());
        assert_eq!(excluded[0].1.scope.tag, "repo");

        let broken = serde_json::json!({"credentials": {"account-policy": {"kimi": {"only": []}}}});
        let error = layers_from_documents([(
            ScopeRef::new("db-org", ConfigScopeTier::Configured),
            &broken,
        )])
        .expect_err("malformed");
        assert!(error.starts_with("db-org"), "{error}");
    }

    proptest! {
        /// INV-1: the admitted list is a subset of the candidates, in order,
        /// and every candidate is either admitted or excluded with a denial.
        #[test]
        fn inv1_filtering_never_admits_what_was_not_a_candidate(
            layers in prop::collection::vec(arb_layer(), 0..4),
            subject in arb_subject(),
            candidates in arb_candidates(),
        ) {
            let denials = denied_accounts(&layers, &subject);
            let (admitted, excluded) = filter_candidates(candidates.clone(), &denials);
            prop_assert_eq!(admitted.len() + excluded.len(), candidates.len());
            let mut rest = candidates.iter();
            for account in &admitted {
                prop_assert!(rest.any(|candidate| candidate == account), "order kept, nothing added");
            }
        }

        /// INV-1 across layers: adding a layer never admits an account the
        /// other layers exclude (monotonic narrowing).
        #[test]
        fn inv1_an_added_layer_never_widens(
            layers in prop::collection::vec(arb_layer(), 0..3),
            extra in arb_layer(),
            subject in arb_subject(),
            candidates in arb_candidates(),
        ) {
            let (before, _) = filter_candidates(candidates.clone(), &denied_accounts(&layers, &subject));
            let mut more = layers.clone();
            more.push(extra);
            let (after, _) = filter_candidates(candidates, &denied_accounts(&more, &subject));
            for account in &after {
                prop_assert!(before.contains(account), "{} admitted only with the extra layer", account.qualified());
            }
        }

        /// The semantics oracle for the dimension the acceptance policy uses:
        /// `allowed-classifications = C` admits exactly when the repository's
        /// trusted class is in C (an unclassified repository never).
        #[test]
        fn classification_only_policy_matches_the_spec_equation(
            classes in subset(CLASSES).prop_filter("set", Option::is_some),
            subject in arb_subject(),
        ) {
            let allowed = classes.clone().unwrap_or_default();
            let policy = AccountRepoPolicy { allowed_classifications: classes, ..Default::default() };
            let expected = subject.classification.as_ref().is_some_and(|class| allowed.contains(class));
            prop_assert_eq!(policy_admits(&policy, &subject).is_ok(), expected);
        }
    }
}
