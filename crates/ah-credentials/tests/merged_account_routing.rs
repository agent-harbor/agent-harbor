// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! After `ah credentials merge OLD --into TARGET`, policies, `default-accounts`
//! and affinity records naming the old name resolve through the alias
//! (`specs/Vault-Account-Credentials.md` § Account identity, Q82 rule 5;
//! `specs/Vault-Account-Credentials-Operations.md` § Selection and limits per
//! account). A merge **aliases** the old name and rewrites no reference, so
//! every resolver must read the alias, or a denial of the old name fails open
//! (issue 2026-12-10, "after an account merge, policies, default accounts and
//! affinity naming the old name do not resolve through the alias").
//!
//! The registry entries are the ones a merge leaves, built through the
//! crate's public API (the vault view's projection for the alias itself):
//!
//! * on a device that holds neither credential, `OLD`'s entry is gone and
//!   `TARGET` carries the alias `old`;
//! * on a device that holds `OLD`'s credential, `OLD`'s entry stays with
//!   `merged_into = target` and `TARGET` carries no alias (the kept entry
//!   keeps the name);
//! * chains (`a → b → c`) and cycles (two unsynced devices merging both ways).
//!
//! The tests are in the `routing` module so the routing filter selects them.

mod routing_merged_accounts {
    use std::io::Write as _;
    use std::path::PathBuf;

    use ah_config_types::account_policy::{AccountPolicyTable, AccountRepoPolicy};
    use ah_config_types::llm_policy::ManagerLlmPolicyConfig;
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
    use ah_config_types::repo::RepoLlmPolicyConfig;
    use ah_credentials::account_policy::{
        AccountDenial, AccountPolicyLayer, denial_for, denied_accounts, filter_candidates,
    };
    use ah_credentials::config::resolve_effective_repo_llm_policy;
    use ah_credentials::remote_policy::{PortableRepoConstraint, PortableRepoLlmPolicy};
    use ah_credentials::routing::{
        ConfiguredAccount, GovernedRepo, RepoMatchSubject, manager_policy_permits,
    };
    use ah_credentials::types::{Account, AccountRegistry, AgentSoftware, HolderRecord};
    use ah_credentials::vault_account::{
        ACCOUNT_CREDENTIAL_FORMAT, AccountEntryMeta, AccountIdentity, AccountVaultView,
        CredentialAccountRef, CredentialEntry, CredentialEntryMeta, CredentialInfo,
        CredentialReuse, EntryState, MintedBy, VaultSnapshot, project,
    };
    use ah_credentials::vault_payload::RegistryVaultPayload;
    use chrono::{DateTime, TimeZone as _, Utc};

    /// One log file per test; its path and size are printed only on failure.
    struct TestLog(PathBuf);

    impl TestLog {
        fn new(name: &str) -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-merged-account-routing-{name}-{}-{nonce}.log",
                std::process::id()
            ));
            std::fs::write(&path, format!("starting {name}\n")).unwrap();
            Self(path)
        }

        fn record(&self, message: &str) {
            writeln!(
                std::fs::OpenOptions::new().append(true).open(&self.0).unwrap(),
                "{message}"
            )
            .unwrap();
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or_default();
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    fn at(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, hour, 0, 0).unwrap()
    }

    /// A live codex account of `name`.
    fn live(name: &str) -> Account {
        Account::new(name.into(), AgentSoftware::Codex)
    }

    /// `TARGET` after `merge old --into target`, on a device that holds
    /// neither credential: the old entry is gone, the target has the alias.
    fn target_with_alias() -> Account {
        let mut target = live("target");
        target.add_alias("old".into());
        target
    }

    /// The registry entry of `name` that a device holding one of its
    /// credentials keeps after `name` was merged into `into` (phase 2 note 5):
    /// removed in the vault, `merged_into` set, still launching here.
    fn kept_entry(name: &str, into: &str) -> Account {
        let mut account = live(name);
        account.vault = Some(AccountVaultView {
            state: EntryState::Removed,
            retired_at: None,
            identity: None,
            revision: 3,
            in_vault: true,
            metadata_only: false,
            unclaimed: false,
            identity_shared_with: Vec::new(),
            merged_into: Some(into.into()),
        });
        account
    }

    /// The policy views a launch builds from the registry
    /// (`ah-cli` `repo_llm_policy.rs`: `ConfiguredAccount::from_account`).
    fn views(accounts: &[Account]) -> Vec<ConfiguredAccount> {
        accounts.iter().map(ConfiguredAccount::from_account).collect()
    }

    fn qualified(accounts: &[ConfiguredAccount]) -> Vec<String> {
        accounts.iter().map(ConfiguredAccount::qualified).collect()
    }

    /// A proprietary repository of the `corp` organization.
    fn corp_repo() -> RepoMatchSubject {
        RepoMatchSubject {
            repo_id: "corp-api".into(),
            classification: Some("proprietary".into()),
            organization: Some("corp".into()),
            ..RepoMatchSubject::default()
        }
    }

    /// The denied set of [`corp_repo`] under one account policy keyed by
    /// `token` that admits open-source code only
    /// (`[credentials.account-policy]`).
    fn denials_of(token: &str) -> Vec<AccountDenial> {
        let mut policies = AccountPolicyTable::new();
        policies.insert(
            token.to_string(),
            AccountRepoPolicy {
                allowed_classifications: Some(vec!["open-source".into()]),
                ..AccountRepoPolicy::default()
            },
        );
        let layer = AccountPolicyLayer {
            scope: ScopeRef::new("user", ConfigScopeTier::Configured),
            policies,
        };
        let denials = denied_accounts(&[layer], &corp_repo());
        assert_eq!(denials.len(), 1, "the policy excludes the repository");
        denials
    }

    /// `(admitted, excluded)` of `candidates` under a denial of `token`.
    fn filtered(candidates: &[Account], token: &str) -> (Vec<String>, Vec<String>) {
        let (admitted, excluded) = filter_candidates(views(candidates), &denials_of(token));
        (
            qualified(&admitted),
            excluded.iter().map(|(account, _)| account.qualified()).collect(),
        )
    }

    /// A trusted `[repo.llm-policy]` with `allowed-accounts = [token]`.
    fn repo_allowing(token: &str) -> GovernedRepo {
        GovernedRepo::new("corp-api").with_layer(
            ScopeRef::new("user", ConfigScopeTier::Configured),
            RepoLlmPolicyConfig {
                allowed_accounts: Some(vec![token.to_string()]),
                ..RepoLlmPolicyConfig::default()
            },
        )
    }

    /// The accounts a repository policy naming `token` permits among `accounts`.
    fn permitted(token: &str, accounts: &[Account]) -> Vec<String> {
        match resolve_effective_repo_llm_policy(&[repo_allowing(token)], &[], &views(accounts)) {
            Ok(policy) => qualified(&policy.permitted_accounts),
            Err(error) => panic!("{token}: no permitted account: {:?}", error.kind),
        }
    }

    /// A denial written for the old name keeps denying the account it became:
    /// the fail-open of the issue (`denial_for` matched the label only).
    #[test]
    fn a_denial_naming_the_old_name_still_denies_after_a_merge() {
        let log = TestLog::new("deny-old");
        let accounts = [target_with_alias(), live("other")];
        for token in ["old", "codex:old"] {
            let (admitted, excluded) = filtered(&accounts, token);
            log.record(&format!(
                "{token}: admitted {admitted:?} excluded {excluded:?}"
            ));
            assert_eq!(excluded, ["codex:target"], "a denial of {token}");
            assert_eq!(admitted, ["codex:other"], "a denial of {token}");
        }
        let target = ConfiguredAccount::from_account(&target_with_alias());
        assert!(denial_for(&denials_of("old"), &target).is_some());
        // An agent-qualified token of another agent names another account.
        let (admitted, excluded) = filtered(&accounts, "claude:old");
        assert_eq!(admitted, ["codex:target", "codex:other"]);
        assert!(excluded.is_empty());
    }

    /// On a device that holds the old credential the old entry stays and
    /// keeps launching, while the target carries no alias: both entries are
    /// one account, and a denial of either name excludes both.
    #[test]
    fn on_a_holder_device_a_denial_of_either_name_covers_both_entries() {
        let log = TestLog::new("holder-deny");
        let accounts = [kept_entry("old", "target"), live("target"), live("other")];
        for token in ["old", "target", "codex:old", "codex:target"] {
            let (admitted, excluded) = filtered(&accounts, token);
            log.record(&format!(
                "{token}: admitted {admitted:?} excluded {excluded:?}"
            ));
            assert_eq!(
                excluded,
                ["codex:old", "codex:target"],
                "a denial of {token}"
            );
            assert_eq!(admitted, ["codex:other"], "a denial of {token}");
        }
    }

    /// A repository policy naming the old name still applies: its
    /// `allowed-accounts` permits the account the old one became, an affinity
    /// record or `--account` naming the old name names a permitted account,
    /// and on a holder device the kept entry and the target are permitted
    /// together under either name.
    #[test]
    fn a_repository_policy_naming_the_old_name_still_applies() {
        let log = TestLog::new("repo-policy-old");
        let accounts = [target_with_alias(), live("other")];
        let policy = resolve_effective_repo_llm_policy(
            &[repo_allowing("codex:old")],
            &[],
            &views(&accounts),
        )
        .unwrap_or_else(|error| panic!("no permitted account: {:?}", error.kind));
        log.record(&format!(
            "permitted {:?}",
            qualified(&policy.permitted_accounts)
        ));
        assert_eq!(qualified(&policy.permitted_accounts), ["codex:target"]);
        assert!(policy.permits_account(&target_with_alias()));
        assert!(!policy.permits_account(&live("other")));
        // `permits_token` checks a session's `associated_account` and an
        // explicit `--account` against the policy.
        assert!(policy.permits_token("old"));
        assert!(policy.permits_token("codex:old"));
        assert!(!policy.permits_token("claude:old"));

        let holder = [kept_entry("old", "target"), live("target"), live("other")];
        for token in ["codex:old", "codex:target"] {
            let names = permitted(token, &holder);
            log.record(&format!("holder, {token}: permitted {names:?}"));
            assert_eq!(
                names,
                ["codex:old", "codex:target"],
                "allowed-accounts = [{token}]"
            );
        }
    }

    /// The `preferred-accounts` of a policy carried to a proxy host
    /// (`PortableRepoLlmPolicy::evaluate`, the host's own accounts) rank the
    /// merged account by its old name, also when the caller's view of the
    /// target carries no alias (a holder device).
    #[test]
    fn preferred_accounts_naming_the_old_name_rank_the_merged_account_first() {
        let log = TestLog::new("preferred-old");
        let portable = |sets: &[&str]| PortableRepoLlmPolicy {
            repositories: vec![PortableRepoConstraint {
                id: "corp-api".into(),
                allowed_providers: None,
                account_sets: vec![sets.iter().map(|token| token.to_string()).collect()],
            }],
            preferred_accounts: vec!["old".into()],
        };
        let policy = portable(&["old", "other"])
            .evaluate(&views(&[live("other"), target_with_alias()]))
            .unwrap_or_else(|error| panic!("no permitted account: {:?}", error.kind));
        log.record(&format!(
            "permitted {:?}",
            qualified(&policy.permitted_accounts)
        ));
        assert_eq!(
            qualified(&policy.permitted_accounts),
            ["codex:target", "codex:other"]
        );
        assert_eq!(policy.preferred_accounts, ["old"]);
        assert_eq!(
            policy.preference_tier(&ConfiguredAccount::from_account(&target_with_alias())),
            0
        );

        let holder = [kept_entry("old", "target"), live("target")];
        let policy = portable(&["target"])
            .evaluate(&views(&holder))
            .unwrap_or_else(|error| panic!("no permitted account: {:?}", error.kind));
        log.record(&format!(
            "holder: permitted {:?}",
            qualified(&policy.permitted_accounts)
        ));
        assert_eq!(
            qualified(&policy.permitted_accounts),
            ["codex:old", "codex:target"]
        );
        assert_eq!(
            policy.preference_tier(&ConfiguredAccount::from_account(&live("target"))),
            0
        );
    }

    /// The Manager's own `allowed-accounts` follows the alias too.
    #[test]
    fn the_managers_allowed_accounts_naming_the_old_name_permit_the_merged_account() {
        let _log = TestLog::new("manager-old");
        let policy = ManagerLlmPolicyConfig {
            allowed_accounts: Some(vec!["old".into()]),
            ..ManagerLlmPolicyConfig::default()
        };
        assert!(manager_policy_permits(
            &policy,
            &ConfiguredAccount::from_account(&target_with_alias())
        ));
        assert!(!manager_policy_permits(
            &policy,
            &ConfiguredAccount::from_account(&live("other"))
        ));
    }

    /// The control: the new name works as it always did.
    #[test]
    fn the_new_name_still_works() {
        let _log = TestLog::new("control-new-name");
        let accounts = [target_with_alias(), live("other")];
        let (admitted, excluded) = filtered(&accounts, "target");
        assert_eq!(excluded, ["codex:target"]);
        assert_eq!(admitted, ["codex:other"]);
        assert_eq!(permitted("codex:target", &accounts), ["codex:target"]);
        let policy = ManagerLlmPolicyConfig {
            allowed_accounts: Some(vec!["target".into()]),
            ..ManagerLlmPolicyConfig::default()
        };
        assert!(manager_policy_permits(
            &policy,
            &ConfiguredAccount::from_account(&target_with_alias())
        ));
    }

    /// `a → b → c`: every name of the chain names the one account, whether
    /// the device kept the entries of `a` and `b` or only `a`'s (then `c`
    /// carries `b` as its alias and `a`'s entry names `b`).
    #[test]
    fn a_chain_of_merges_is_one_account_under_every_name() {
        let log = TestLog::new("chain");
        let kept = [
            kept_entry("a", "b"),
            kept_entry("b", "c"),
            live("c"),
            live("other"),
        ];
        for token in ["a", "b", "c", "codex:a"] {
            let (admitted, excluded) = filtered(&kept, token);
            log.record(&format!(
                "kept {token}: admitted {admitted:?} excluded {excluded:?}"
            ));
            assert_eq!(
                excluded,
                ["codex:a", "codex:b", "codex:c"],
                "a denial of {token}"
            );
            assert_eq!(admitted, ["codex:other"], "a denial of {token}");
        }
        let mut c = live("c");
        c.add_alias("b".into());
        let partial = [kept_entry("a", "b"), c, live("other")];
        for token in ["a", "b", "c"] {
            let (admitted, excluded) = filtered(&partial, token);
            log.record(&format!(
                "partial {token}: admitted {admitted:?} excluded {excluded:?}"
            ));
            assert_eq!(excluded, ["codex:a", "codex:c"], "a denial of {token}");
            assert_eq!(admitted, ["codex:other"], "a denial of {token}");
        }
    }

    /// Two unsynced devices merging `a` into `b` and `b` into `a` leave a
    /// cycle of `merged_into` records the vault keeps; resolution ends and
    /// treats the cycle as one account.
    #[test]
    fn a_cycle_of_merges_ends_and_is_one_account() {
        let log = TestLog::new("cycle");
        let two = [kept_entry("a", "b"), kept_entry("b", "a"), live("other")];
        for token in ["a", "b"] {
            let (admitted, excluded) = filtered(&two, token);
            log.record(&format!(
                "two {token}: admitted {admitted:?} excluded {excluded:?}"
            ));
            assert_eq!(excluded, ["codex:a", "codex:b"], "a denial of {token}");
            assert_eq!(admitted, ["codex:other"], "a denial of {token}");
        }
        let three = [
            kept_entry("a", "b"),
            kept_entry("b", "c"),
            kept_entry("c", "a"),
        ];
        let (admitted, excluded) = filtered(&three, "c");
        log.record(&format!(
            "three: admitted {admitted:?} excluded {excluded:?}"
        ));
        assert_eq!(excluded, ["codex:a", "codex:b", "codex:c"]);
        assert!(admitted.is_empty());
    }

    /// Only a recorded merge joins entries: a live account re-created under a
    /// name that is another account's alias is not that account, and a merge
    /// record of one agent never joins another agent's account. These hold at
    /// the base too; they bound the fix (an allowance must not widen).
    #[test]
    fn a_name_shared_without_a_merge_record_joins_nothing() {
        let log = TestLog::new("no-merge-no-join");
        let accounts = [target_with_alias(), live("old")];
        let (admitted, excluded) = filtered(&accounts, "target");
        log.record(&format!("admitted {admitted:?} excluded {excluded:?}"));
        assert_eq!(excluded, ["codex:target"]);
        assert_eq!(admitted, ["codex:old"]);
        assert_eq!(permitted("codex:target", &accounts), ["codex:target"]);

        let mut claude_old = Account::new("old".into(), AgentSoftware::Claude);
        claude_old.vault = kept_entry("old", "target").vault;
        let (admitted, excluded) = filtered(&[claude_old, live("target")], "codex:target");
        log.record(&format!(
            "cross-agent: admitted {admitted:?} excluded {excluded:?}"
        ));
        assert_eq!(excluded, ["codex:target"]);
        assert_eq!(admitted, ["claude:old"]);

        // A merge record joins an entry of its own agent only (a merge of two
        // agents is refused): a claude account that happens to be called
        // `target`, listed first, is not the codex `target` that the codex
        // `old` was merged into, so it never answers to `old`.
        let claude_target = Account::new("target".into(), AgentSoftware::Claude);
        let accounts = [claude_target, kept_entry("old", "target"), live("target")];
        let (admitted, excluded) = filtered(&accounts, "claude:old");
        log.record(&format!(
            "same name, other agent: admitted {admitted:?} excluded {excluded:?}"
        ));
        assert!(
            excluded.is_empty(),
            "a denial of claude:old excluded {excluded:?}"
        );
        assert_eq!(admitted, ["claude:target", "codex:old", "codex:target"]);
    }

    /// A view of a registry entry is the same entry however it was built: a
    /// caller's `ConfiguredAccount::new` (no merge names) equals, hashes like
    /// and is permitted like the resolver's aliased `from_account` view, so
    /// reading the alias never makes a permitted account unpermitted. Holds
    /// at the base too; it bounds the fix.
    #[test]
    fn a_view_without_merge_names_is_still_the_same_entry() {
        let _log = TestLog::new("view-identity");
        let bare = ConfiguredAccount::new(
            "codex",
            "target",
            Some(ah_config_types::llm_policy::UpstreamLlmProvider::Openai),
        );
        let aliased = ConfiguredAccount::from_account(&target_with_alias());
        assert_eq!(bare, aliased);
        let set: std::collections::HashSet<ConfiguredAccount> = [aliased].into_iter().collect();
        assert!(set.contains(&bare));
        let policy = resolve_effective_repo_llm_policy(
            &[repo_allowing("codex:target")],
            &[],
            &views(&[target_with_alias()]),
        )
        .unwrap_or_else(|error| panic!("no permitted account: {:?}", error.kind));
        assert!(policy.permits(&bare));
        assert_eq!(policy.rank(&bare), Some(0));
    }

    /// One account entry of the vault, held by another device; `merged_into`
    /// makes it the tombstone a merge writes.
    fn vault_entry(
        name: &str,
        aliases: &[&str],
        merged_into: Option<&str>,
    ) -> RegistryVaultPayload {
        vault_entry_of(name, at(1), aliases, merged_into)
    }

    /// [`vault_entry`] of the generation `created` (the account entry's
    /// `created`, which a name removed and added again changes).
    fn vault_entry_of(
        name: &str,
        created: DateTime<Utc>,
        aliases: &[&str],
        merged_into: Option<&str>,
    ) -> RegistryVaultPayload {
        let mut account = live(name);
        account.created = created;
        for alias in aliases {
            account.add_alias((*alias).to_string());
        }
        let mut holder = HolderRecord::new("dev-custodian", "");
        holder.since = at(1);
        let mut payload = RegistryVaultPayload::tombstone(&account, holder);
        let mut meta = AccountEntryMeta::first(
            "dev-custodian",
            AccountIdentity::unknown("openai-chatgpt"),
            at(2),
        );
        if let Some(target) = merged_into {
            meta.state = EntryState::Removed;
            meta.merged_into = Some(target.to_string());
        }
        payload.entry = Some(meta);
        payload
    }

    /// The vault view of a chain `a → b → c` on a device that holds none of
    /// the credentials: a merge records only the absorbed name on the target
    /// (`c` names `b`; `a` is left on the tombstones), so the view carries
    /// every absorbed name to the last account. `default-accounts.codex =
    /// "a"` then resolves through the alias-aware lookup, and a policy naming
    /// `a` names `c`. A cycle of tombstones adds nothing and ends.
    #[test]
    fn the_vault_view_carries_a_chains_absorbed_names_to_the_last_account() {
        let log = TestLog::new("view-chain");
        let snapshot = VaultSnapshot {
            accounts: vec![
                vault_entry("a", &[], Some("b")),
                vault_entry("b", &["a"], Some("c")),
                vault_entry("c", &["b"], None),
                // Each names the other as merged into it, so every hop of
                // the cycle is a current merge and only the visited set
                // ends the walk.
                vault_entry("x", &["y"], Some("y")),
                vault_entry("y", &["x"], Some("x")),
                vault_entry("d", &[], None),
            ],
            ..VaultSnapshot::default()
        };
        let mut registry = AccountRegistry::new();
        project(&mut registry, &snapshot, Some("dev-laptop"), at(9));
        let listed: Vec<(String, Vec<String>)> = registry
            .accounts
            .iter()
            .map(|account| (account.name.clone(), account.aliases.clone()))
            .collect();
        log.record(&format!("listed {listed:?}"));
        let c = registry
            .find_account_by_name_and_agent("c", &AgentSoftware::Codex)
            .expect("c is listed");
        assert!(c.has_alias("b"), "{listed:?}");
        assert!(c.has_alias("a"), "{listed:?}");
        assert_eq!(
            registry.find_account("a").map(|account| account.name.as_str()),
            Some("c")
        );
        assert!(ConfiguredAccount::from_account(c).matches_token("codex:a"));
        let d = registry
            .find_account_by_name_and_agent("d", &AgentSoftware::Codex)
            .expect("d is listed");
        assert!(d.aliases.is_empty(), "{listed:?}");
        for merged_away in ["a", "b", "x", "y"] {
            assert!(
                registry
                    .find_account_by_name_and_agent(merged_away, &AgentSoftware::Codex)
                    .is_none(),
                "{merged_away} is not listed: {listed:?}"
            );
        }
    }

    /// The credential `id` as the vault records it under the account `name`
    /// of the generation `created`: a login's own entry, or, under the
    /// target's name and generation, the copy a merge re-records (Q82 rule
    /// 5, its first write).
    fn credential_entry(id: &str, name: &str, created: DateTime<Utc>) -> CredentialEntry {
        CredentialEntry {
            format: ACCOUNT_CREDENTIAL_FORMAT.into(),
            account: CredentialAccountRef {
                name: name.into(),
                agent: AgentSoftware::Codex,
                created,
            },
            credential: CredentialInfo {
                id: id.into(),
                label: "dev-laptop".into(),
                kind: CredentialReuse::NonReusable,
                credential_kind: None,
                minted_at: at(1),
                minted_on: "dev-laptop".into(),
                minted_by: MintedBy::Migration,
                family_sha256: format!("family-{id}"),
                provider_account_sha256: String::new(),
            },
            holder: None,
            secret: None,
            secret_in: None,
            entry: CredentialEntryMeta {
                revision: 1,
                state: EntryState::Active,
                retired_at: None,
                updated_at: at(2),
                updated_by: "dev-laptop".into(),
            },
        }
    }

    /// The registry of the device that holds `old`'s credential, projected
    /// after `merge old --into target`: the merge moved the credential into
    /// the `target` created at hour 2, and the vault's `target` is now the
    /// one created at `target_created`. The target lists no alias `old` (as
    /// after an operator removed it), so only the moved credential ties the
    /// merge to the target's generation.
    fn holder_device_after_merge(target_created: DateTime<Utc>) -> AccountRegistry {
        let snapshot = VaultSnapshot {
            accounts: vec![
                vault_entry_of("old", at(1), &[], Some("target")),
                vault_entry_of("target", target_created, &[], None),
            ],
            credentials: vec![
                credential_entry("c-old", "old", at(1)),
                credential_entry("c-old", "target", at(2)),
                credential_entry("c-new", "target", at(5)),
            ],
            ..VaultSnapshot::default()
        };
        let mut registry = AccountRegistry::new();
        registry.accounts.push(live("old"));
        project(&mut registry, &snapshot, Some("dev-laptop"), at(9));
        registry
    }

    /// A merge joins the account it was made into, never a later account of
    /// the same name: after `target` was removed and created again, the
    /// entry the holder device kept for `old` reads as removed, and a policy
    /// that allows `old` does not extend to the new `target` (the merge
    /// record names the target by label only; the generation of the moved
    /// credential tells the two apart). The control is the same device
    /// while the merge's `target` is still the vault's.
    #[test]
    fn a_merge_never_joins_an_account_created_again_under_the_targets_name() {
        let log = TestLog::new("recreated-target");
        for (target_created, joined) in [(at(2), true), (at(5), false)] {
            let registry = holder_device_after_merge(target_created);
            let old = registry
                .find_account_by_name_and_agent("old", &AgentSoftware::Codex)
                .expect("the holder keeps the old entry");
            let merged_into = old.vault.as_ref().and_then(|view| view.merged_into.clone());
            let allowed = permitted("codex:old", &registry.accounts);
            log.record(&format!(
                "target created {target_created}: old merged_into {merged_into:?}, \
                 a policy allowing old permits {allowed:?}"
            ));
            if joined {
                assert_eq!(merged_into.as_deref(), Some("target"));
                assert_eq!(allowed, ["codex:old", "codex:target"]);
            } else {
                assert_eq!(merged_into, None, "a merge into the earlier target");
                assert_eq!(ConfiguredAccount::from_account(old).merged_into, None);
                assert_eq!(
                    allowed,
                    ["codex:old"],
                    "the new target is not the merged one"
                );
            }
        }
    }

    /// `a` merged into `b`, then `b` merged into `c` (which lists `b`); the
    /// tombstone of `b` is of the generation `b_created` and lists no alias,
    /// so the moved credential of `a` decides whether `a`'s merge was into
    /// this `b`.
    fn chain_through(b_created: DateTime<Utc>) -> AccountRegistry {
        let snapshot = VaultSnapshot {
            accounts: vec![
                vault_entry_of("a", at(1), &[], Some("b")),
                vault_entry_of("b", b_created, &[], Some("c")),
                vault_entry_of("c", at(3), &["b"], None),
            ],
            credentials: vec![
                credential_entry("c-a", "a", at(1)),
                credential_entry("c-a", "b", at(2)),
                credential_entry("c-b", "b", b_created),
                credential_entry("c-b", "c", at(3)),
            ],
            ..VaultSnapshot::default()
        };
        let mut registry = AccountRegistry::new();
        project(&mut registry, &snapshot, Some("dev-laptop"), at(9));
        registry
    }

    /// A chain carries a name only through current merges: when `b` was
    /// removed and created again (hour 4) before the new `b` was merged into
    /// `c`, `a` had been merged into the earlier `b`, and `c` answers to `b`
    /// only. The control is the chain whose `b` is the one `a` was merged
    /// into (hour 2).
    #[test]
    fn a_chain_through_an_account_created_again_stops_at_it() {
        let log = TestLog::new("recreated-chain");
        for (b_created, reaches) in [(at(2), true), (at(4), false)] {
            let registry = chain_through(b_created);
            let c = registry
                .find_account_by_name_and_agent("c", &AgentSoftware::Codex)
                .expect("c is listed");
            log.record(&format!("b created {b_created}: c aliases {:?}", c.aliases));
            let view = ConfiguredAccount::from_account(c);
            assert!(view.matches_token("codex:b"), "{:?}", c.aliases);
            assert_eq!(view.matches_token("codex:a"), reaches, "{:?}", c.aliases);
            assert_eq!(
                registry.find_account("a").map(|account| account.name.as_str()),
                reaches.then_some("c")
            );
        }
    }
}
