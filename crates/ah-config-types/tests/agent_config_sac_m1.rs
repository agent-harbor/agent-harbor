// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M1 (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`):
//! the `[agent-config]` section through the real configuration loading path.
//!
//! Every test writes real configuration files into a temporary directory,
//! loads them with `config-core`'s `load_all` (the loader every `ah` command
//! uses, schema and layer validation included) and resolves the section with
//! `Resolved::agent_config`, the resolver every reader of the section uses.
//!
//! No mocks. The one stand-in is the consent answer: a `HashSet` of consented
//! queries rather than `ah_local_db::HookConsentStore`, because this crate may
//! not depend on the database crate. The store's own keying is tested in
//! `ah-local-db`, and `ah-cli`'s `agent_config_consent` tests the lookup
//! through the store.
//!
//! Each test writes its log to `.result/sac-m1-tests/` and prints its path
//! only when it fails.

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_config_types::agent_config::{
    AgentConfigResolution, ApprovalMode, ConsentQuery, NoConsent, SecurityState,
};
use ah_config_types::policy_floor::{SecurityCriticalKey, SessionPolicy};
use config_core::paths::Paths;
use config_core::{FileLayerPolicy, InjectedLayer, Resolved, Scope, load_all};

/// A per-test log file, reported on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m1-tests");
        fs::create_dir_all(&root).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(root)
            .expect("create the log")
            .keep()
            .expect("keep the log");
        Self { file, path }
    }

    fn record(&mut self, label: &str, value: impl std::fmt::Debug) {
        let _ = writeln!(self.file, "== {label}\n{value:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "SAC-M1 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The system, user, repository and `--config` files of one test, under a
/// fresh temporary directory.
struct Layers {
    _temp: tempfile::TempDir,
    paths: Paths,
}

impl Layers {
    fn new(user: &str, repo: &str, cli_config: Option<&str>) -> Self {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let paths = Paths {
            system: write(temp.path(), "system/config.toml", ""),
            user: write(temp.path(), "user/config.toml", user),
            repo: Some(write(temp.path(), "repo/.agents/config.toml", repo)),
            repo_user: None,
            cli_config: cli_config.map(|body| write(temp.path(), "cli/extra.toml", body)),
        };
        Self { _temp: temp, paths }
    }

    fn load(&self) -> Resolved {
        load_all(&self.paths, None).expect("the layers load")
    }

    fn repo(&self) -> String {
        self.paths.repo.as_ref().expect("repo path").display().to_string()
    }

    fn user(&self) -> String {
        self.paths.user.display().to_string()
    }
}

fn write(root: &Path, relative: &str, body: &str) -> PathBuf {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, body).expect("write");
    path
}

fn names<T>(items: &std::collections::BTreeMap<String, T>) -> Vec<&str> {
    items.keys().map(String::as_str).collect()
}

/// SAC-M1 Verification: commands from the user, repository and command-line
/// (`--config`) layers accumulate by name; `enabled = false` removes an
/// inherited command; a name two layers define resolves to the higher layer's
/// definition, whole, and `--explain` names the winning layer.
#[test]
fn sac_m1_commands_merge_across_layers() {
    let mut log = TestLog::new("sac_m1_commands_merge_across_layers");
    let layers = Layers::new(
        r#"
[agent-config.commands.review]
description = "Review a file (user)"
argument-hint = "<file> [focus]"
arguments = ["file", "focus"]
prompt = "Review $file. Focus on: $focus."

[agent-config.commands.lint]
description = "Lint"
prompt = "Lint $ARGUMENTS"

[agent-config.commands.old]
description = "Old"
prompt = "Old"
"#,
        r#"
[agent-config.commands.review]
description = "Review a file (repo)"
prompt-file = "prompts/review.md"

[agent-config.commands."git:summary"]
description = "Summarise the branch"
prompt = "Summarise this branch for a PR description."

[agent-config.commands.lint]
enabled = false
"#,
        Some(
            r#"
[agent-config.commands.cli-only]
description = "From --config"
prompt = "Hello"

[agent-config.commands.old]
enabled = false
"#,
        ),
    );
    let resolved = layers.load();
    log.record("layer errors", &resolved.layer_errors);
    assert!(resolved.layer_errors.is_empty(), "every layer loads");
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("resolution", &config);

    // Accumulate: each layer's own names are all in effect.
    assert_eq!(
        names(&config.commands),
        ["cli-only", "git:summary", "review"],
        "user, repository and --config commands accumulate, minus the removed ones"
    );
    // `enabled = false` removes what a lower layer declared, and says where.
    for (key, by) in [
        ("agent-config.commands.lint", "repo"),
        ("agent-config.commands.old", "cli-config"),
    ] {
        let removed = config
            .removed
            .iter()
            .find(|removed| removed.key == key)
            .unwrap_or_else(|| panic!("{key} is reported removed"));
        assert_eq!(removed.removed_by.scope.tag, by, "{key}");
        assert_eq!(
            removed.defined_by.as_ref().map(|layer| layer.scope.tag.as_str()),
            Some("user"),
            "{key} names the layer that defined it"
        );
    }
    // Same name: the repository layer's definition wins whole — its
    // prompt-file, with none of the user definition's fields mixed in.
    let review = &config.commands["review"];
    assert_eq!(review.defined_by.scope.tag, "repo");
    assert_eq!(
        review.entry.prompt_file.as_deref(),
        Some("prompts/review.md")
    );
    assert_eq!(
        review.entry.prompt, None,
        "no field of the user definition survives"
    );
    assert_eq!(review.entry.arguments, None);
    assert_eq!(
        review.entry.description.as_deref(),
        Some("Review a file (repo)")
    );
    assert_eq!(
        review.replaced.iter().map(|layer| layer.scope.tag.as_str()).collect::<Vec<_>>(),
        ["user"]
    );

    // `--explain` names the winning layer and its file, and the replaced one.
    let explain = config.explain("agent-config.commands.review").expect("an agent-config key");
    log.record("explain review", &explain);
    assert!(
        explain.contains(&format!("defined by: repo layer ({})", layers.repo())),
        "{explain}"
    );
    assert!(
        explain.contains(&format!(
            "replaces the definition from: user layer ({})",
            layers.user()
        )),
        "{explain}"
    );
    // A field's key explains its item.
    let explain_field = config
        .explain("agent-config.commands.review.prompt-file")
        .expect("an agent-config key");
    assert!(
        explain_field.contains("defined by: repo layer"),
        "{explain_field}"
    );
    let explain_lint = config.explain("agent-config.commands.lint").expect("an agent-config key");
    log.record("explain lint", &explain_lint);
    assert!(
        explain_lint.contains("removed by `enabled = false` in the repo layer")
            && explain_lint.contains("defined by the user layer"),
        "{explain_lint}"
    );
    // The per-key provenance the generic `--explain` reads agrees.
    assert_eq!(
        resolved.provenance.winner.get("agent-config.commands.review.prompt-file"),
        Some(&Scope::Repo)
    );

    // Positive control for "whole": with no repository layer the user's
    // definition, with its arguments, is in effect.
    let without_repo = Layers::new(
        r#"
[agent-config.commands.review]
description = "Review a file (user)"
arguments = ["file"]
prompt = "Review $file."
"#,
        "",
        None,
    );
    let config = without_repo.load().agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("without repo", &config);
    let review = &config.commands["review"];
    assert_eq!(review.defined_by.scope.tag, "user");
    assert_eq!(
        review.entry.arguments.as_deref(),
        Some(&["file".to_string()][..])
    );
    // No command here runs a shell, so nothing asked for consent.
    assert!(config.security.is_empty(), "{:#?}", config.security);
}

/// The repository layer's permission requests of SAC-M1's second test.
const REPO_PERMISSIONS: &str = r#"
[agent-config.permissions]
allow = ["shell(git push*)"]
ask = ["web-fetch"]
deny = ["read(**/.env)"]
approval-mode = "never-ask"
"#;

fn rules(list: &[ah_config_types::agent_config::Sourced<String>]) -> Vec<(&str, &str)> {
    list.iter()
        .map(|rule| (rule.value.as_str(), rule.layer.scope.tag.as_str()))
        .collect()
}

fn mode(config: &AgentConfigResolution) -> Option<(ApprovalMode, &str)> {
    config
        .permissions
        .approval_mode
        .as_ref()
        .map(|mode| (mode.value, mode.layer.scope.tag.as_str()))
}

/// SAC-M1 Verification: an `allow` rule or a looser `approval-mode` from the
/// repository layer is withheld until consented, while its `deny` and `ask`
/// rules apply at once (Permissions.md § Merge and trust).
#[test]
fn sac_m1_repo_permission_allow_needs_consent() {
    let mut log = TestLog::new("sac_m1_repo_permission_allow_needs_consent");
    let layers = Layers::new(
        r#"
[agent-config.permissions]
allow = ["read"]
deny = ["shell(rm -rf*)"]
approval-mode = "accept-edits"
"#,
        REPO_PERMISSIONS,
        None,
    );
    let resolved = layers.load();
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );

    // 1. Nothing consented.
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("no consent", &config);
    assert_eq!(
        rules(&config.permissions.allow),
        [("read", "user")],
        "the repo allow is withheld"
    );
    assert_eq!(
        rules(&config.permissions.deny),
        [("shell(rm -rf*)", "user"), ("read(**/.env)", "repo")],
        "a repo deny applies at once, beside the user's"
    );
    assert_eq!(
        rules(&config.permissions.ask),
        [("web-fetch", "repo")],
        "a repo ask applies at once"
    );
    assert_eq!(
        mode(&config),
        Some((ApprovalMode::AcceptEdits, "user")),
        "the looser repo mode is withheld; the user's stands"
    );
    let pending: Vec<&ConsentQuery> = config.pending_consent().collect();
    log.record("pending", &pending);
    let allow_query = ConsentQuery {
        key: "agent-config.permissions.allow".into(),
        text: "shell(git push*)".into(),
        scope: "repo".into(),
    };
    let mode_query = ConsentQuery {
        key: "agent-config.permissions.approval-mode".into(),
        text: "never-ask".into(),
        scope: "repo".into(),
    };
    assert_eq!(pending, [&allow_query, &mode_query]);
    assert_eq!(
        config.consent_candidates,
        [allow_query.clone(), mode_query.clone()]
    );
    // The deny and ask rules are recorded as narrowing, not as consent questions.
    for value in config.security.iter().filter(|value| {
        matches!(
            value.key,
            SecurityCriticalKey::AgentConfigPermissionsDeny
                | SecurityCriticalKey::AgentConfigPermissionsAsk
        )
    }) {
        let expected = if value.layer.scope.tag == "repo" {
            SecurityState::Narrowing
        } else {
            SecurityState::Trusted
        };
        assert_eq!(value.state, expected, "{value:?}");
    }

    // 2. The allow rule consented: it applies; the mode still waits.
    let consented: HashSet<ConsentQuery> = [allow_query.clone()].into();
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &consented);
    log.record("allow consented", &config);
    assert_eq!(
        rules(&config.permissions.allow),
        [("read", "user"), ("shell(git push*)", "repo")]
    );
    assert_eq!(mode(&config), Some((ApprovalMode::AcceptEdits, "user")));

    // 3. Both consented: the repo's looser mode applies too.
    let consented: HashSet<ConsentQuery> = [allow_query.clone(), mode_query.clone()].into();
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &consented);
    log.record("both consented", &config);
    assert_eq!(mode(&config), Some((ApprovalMode::NeverAsk, "repo")));

    // 4. A consent binds the exact text: a changed rule is a new question.
    let changed = Layers::new(
        "",
        &REPO_PERMISSIONS.replace("git push*", "git push --force*"),
        None,
    );
    let config = changed.load().agent_config(SessionPolicy::UNRESTRICTED, &consented);
    log.record("changed rule", &config);
    assert!(
        config.permissions.allow.is_empty(),
        "the old consent does not cover a new rule"
    );

    // 5. A stricter repo mode applies at once, with no question asked.
    let stricter = Layers::new(
        "[agent-config.permissions]\napproval-mode = \"accept-edits\"\n",
        "[agent-config.permissions]\napproval-mode = \"plan\"\n",
        None,
    );
    let config = stricter.load().agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("stricter mode", &config);
    assert_eq!(mode(&config), Some((ApprovalMode::Plan, "repo")));
    assert_eq!(config.pending_consent().count(), 0);

    // 6. Under a third-party grant consent cannot admit the repo's allow rule
    // or looser mode; its deny and ask rules still apply.
    let config = resolved.agent_config(SessionPolicy::THIRD_PARTY, &consented);
    log.record("third-party grant", &config);
    assert_eq!(rules(&config.permissions.allow), [("read", "user")]);
    assert_eq!(mode(&config), Some((ApprovalMode::AcceptEdits, "user")));
    assert_eq!(config.permissions.deny.len(), 2);
    let refused: Vec<_> = config
        .security
        .iter()
        .filter(|value| matches!(value.state, SecurityState::RefusedByGrant { .. }))
        .map(|value| value.consent.key.as_str())
        .collect();
    assert_eq!(
        refused,
        [
            "agent-config.permissions.allow",
            "agent-config.permissions.approval-mode"
        ]
    );
}

/// SAC-M1 Verification: an unknown named placeholder, a bad command name and
/// an unbalanced `!{` are rejected, each with its key, and with the layer it
/// is in.
#[test]
fn sac_m1_template_validation_errors() {
    let mut log = TestLog::new("sac_m1_template_validation_errors");
    let layers = Layers::new(
        r#"
[agent-config.commands.fine]
description = "Unaffected by the repository's broken layer"
prompt = "Fine $ARGUMENTS"
"#,
        r#"
[agent-config.commands.review]
description = "Review"
arguments = ["file"]
prompt = "Review $file. Focus on: $focus."

[agent-config.commands.Review_Bad]
description = "Bad name"
prompt = "x"

[agent-config.commands.summary]
description = "Summary"
prompt = "Summarise:\n!{git log --oneline"
"#,
        None,
    );

    // The ordinary loader reports the layer and drops it.
    let resolved = layers.load();
    log.record("layer errors", &resolved.layer_errors);
    let [error] = resolved.layer_errors.as_slice() else {
        panic!(
            "exactly the repository layer fails: {:#?}",
            resolved.layer_errors
        );
    };
    assert_eq!(error.scope, Scope::Repo);
    let message = error.to_string();
    log.record("message", &message);
    assert!(message.contains("configuration_layer_invalid"), "{message}");
    assert!(
        message.contains(&layers.repo()),
        "the message names the layer's file: {message}"
    );
    assert!(
        message.contains("Repo-scope"),
        "the message names the layer's scope: {message}"
    );
    for (key, problem) in [
        (
            "agent-config.commands.review.prompt",
            "unknown placeholder `$focus` (the placeholders are `$ARGUMENTS`, `$1` to `$9`, \
             `$$`, and the names in `arguments`: file)",
        ),
        (
            "agent-config.commands.Review_Bad",
            "`Review_Bad` is not a valid name: use lowercase ASCII letters, digits and `-`",
        ),
        (
            "agent-config.commands.summary.prompt",
            "unbalanced `!{`: no matching `}` closes it",
        ),
    ] {
        assert!(
            message.contains(&format!("{key}: {problem}")),
            "missing `{key}: {problem}` in {message}"
        );
    }
    // The broken layer contributes nothing; the user layer's command stands.
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    assert_eq!(names(&config.commands), ["fine"]);

    // The strict loader refuses with the same key and layer.
    let refusal =
        config_core::load_all_with_policy(&layers.paths, None, &[], FileLayerPolicy::RejectInvalid)
            .expect_err("strict loading refuses the layer")
            .to_string();
    log.record("strict refusal", &refusal);
    assert!(refusal.contains(&layers.repo()), "{refusal}");
    assert!(refusal.contains("agent-config.commands.review.prompt: unknown placeholder `$focus`"));

    // A database layer is not read through the file loader; the resolver
    // validates it and names the key and the layer's fragment the same way.
    let injected = InjectedLayer::with_fragment(
        Scope::DbRepo,
        serde_json::json!({
            "agent-config": { "commands": { "deploy": {
                "description": "Deploy", "prompt": "Deploy !{make deploy"
            } } }
        }),
        "repo-fragment",
    );
    let resolved =
        config_core::load_all_with_injected(&Layers::new("", "", None).paths, None, &[injected])
            .expect("loads");
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("database layer", &config.faults);
    let fault = config
        .faults
        .first()
        .expect("the database layer's fault is reported")
        .to_string();
    assert_eq!(
        fault,
        "agent-config.commands.deploy.prompt (in the db-repo layer (database fragment \
         repo-fragment)): unbalanced `!{`: no matching `}` closes it"
    );
    assert!(
        config.commands.is_empty(),
        "the faulty section contributes nothing"
    );
}

/// A hook from the repository layer needs consent like `branch.post-create`;
/// hooks accumulate across layers, an entry with a lower layer's `id`
/// replaces it, and `enabled = false` with the `id` removes it.
#[test]
fn hooks_accumulate_replace_by_id_and_need_consent_from_the_repository() {
    let mut log =
        TestLog::new("hooks_accumulate_replace_by_id_and_need_consent_from_the_repository");
    let layers = Layers::new(
        r#"
[[agent-config.hooks]]
id = "fmt"
event = "post-tool-use"
matcher = "edit"
command = ["just", "fmt-changed"]

[[agent-config.hooks]]
id = "notify"
event = "stop"
command = "notify-send done"
"#,
        r#"
[[agent-config.hooks]]
id = "fmt"
event = "post-tool-use"
matcher = "edit"
command = ["cargo", "fmt"]

[[agent-config.hooks]]
id = "notify"
enabled = false

[[agent-config.hooks]]
event = "session-start"
command = "./scripts/prime-cache.sh"
"#,
        None,
    );
    let resolved = layers.load();
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("no consent", &config);
    let ids: Vec<&str> = config.hooks.iter().map(|hook| hook.name.as_str()).collect();
    // The repo's replacement of `fmt` and its new hook are withheld; its
    // removal of `notify` narrows and applies.
    assert_eq!(ids, ["fmt"]);
    assert_eq!(config.hooks[0].defined_by.scope.tag, "user");
    assert!(config.removed.iter().any(|removed| removed.key == "agent-config.hooks.notify"));
    let pending: Vec<_> = config.pending_consent().map(|query| query.key.clone()).collect();
    assert_eq!(pending.len(), 2, "{pending:?}");
    assert_eq!(pending[0], "agent-config.hooks.fmt");
    assert!(
        pending[1].starts_with("agent-config.hooks.h-"),
        "a default id: {pending:?}"
    );

    let consented: HashSet<_> = config.consent_candidates.iter().cloned().collect();
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &consented);
    log.record("consented", &config);
    let ids: Vec<&str> = config.hooks.iter().map(|hook| hook.name.as_str()).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(config.hooks[0].name, "fmt");
    assert_eq!(config.hooks[0].defined_by.scope.tag, "repo");
    assert_eq!(config.hooks[0].replaced[0].scope.tag, "user");
}

/// Under a third-party grant the invoking user's own input cannot loosen
/// `agent-config.permissions.approval-mode` or switch
/// `agent-config.dangerous-command-guard` off, through the real loader. That
/// input is the managed file beside the system file, the environment,
/// `--config` and the command line. Each such value is refused with
/// `third_party_repo_agent_config_forbidden` (README § Security), and the system
/// file's `ask` and `true` stay in effect. Without a grant each applies (the
/// control). The system file holds the configured values because it is the one
/// configured layer below all four: the managed file sits above it and below
/// the user file.
///
/// The environment layer is injected at `Scope::Env`, the scope and tier
/// `config-core` gives its `AH_*` overlay. The overlay itself cannot spell an
/// `[agent-config]` key: it does not split variable names on a separator.
#[test]
fn policy_floor_refuses_the_invoking_users_looser_mode_and_guard_off_under_a_grant() {
    let mut log = TestLog::new(
        "policy_floor_refuses_the_invoking_users_looser_mode_and_guard_off_under_a_grant",
    );
    let floor = "[agent-config]\ndangerous-command-guard = true\n\
                 [agent-config.permissions]\napproval-mode = \"ask\"\n";
    let looser = "[agent-config]\ndangerous-command-guard = false\n\
                  [agent-config.permissions]\napproval-mode = \"never-ask\"\n";
    let looser_json = serde_json::json!({
        "agent-config": {
            "dangerous-command-guard": false,
            "permissions": { "approval-mode": "never-ask" }
        }
    });

    let with_floor = |cli_config: Option<&str>| {
        let layers = Layers::new("", "", cli_config);
        fs::write(&layers.paths.system, floor).expect("write the system file");
        layers
    };

    // The managed file is the per-account file beside the (temporary) system
    // file. `AH_MANAGED_CONFIG` would name another file, outside this test.
    let managed = with_floor(None);
    let (managed_path, source) =
        config_core::paths::managed_config_path_with_source(&managed.paths.system)
            .expect("a managed file path beside the system file");
    assert_eq!(
        source,
        config_core::paths::ManagedConfigSource::PerAccountDefault,
        "this test needs AH_MANAGED_CONFIG unset"
    );
    assert!(
        managed_path.starts_with(managed._temp.path()),
        "{}",
        managed_path.display()
    );
    fs::create_dir_all(managed_path.parent().expect("parent")).expect("mkdir");
    fs::write(&managed_path, looser).expect("write the managed file");

    let plain = with_floor(None);
    let cli_config = with_floor(Some(looser));
    let cases: [(&str, Resolved); 4] = [
        ("managed", managed.load()),
        (
            "environment",
            config_core::load_all_with_injected(
                &plain.paths,
                None,
                &[InjectedLayer::new(Scope::Env, looser_json.clone())],
            )
            .expect("loads"),
        ),
        ("cli-config", cli_config.load()),
        (
            "command-line",
            load_all(&plain.paths, Some(&looser_json)).expect("loads"),
        ),
    ];

    let effective = |config: &AgentConfigResolution| {
        (
            config
                .permissions
                .approval_mode
                .as_ref()
                .map(|mode| (mode.value, mode.layer.scope.tag.clone())),
            config
                .dangerous_command_guard
                .as_ref()
                .map(|guard| (guard.value, guard.layer.scope.tag.clone())),
        )
    };
    let states = |config: &AgentConfigResolution, tag: &str| {
        let mut states: Vec<(String, SecurityState)> = config
            .security
            .iter()
            .filter(|value| value.layer.scope.tag == tag)
            .map(|value| (value.item.clone(), value.state.clone()))
            .collect();
        states.sort_by(|a, b| a.0.cmp(&b.0));
        states
    };
    let refused = SecurityState::RefusedByGrant {
        id: "third_party_repo_agent_config_forbidden",
    };
    for (tag, resolved) in cases {
        assert!(
            resolved.layer_errors.is_empty(),
            "{tag}: {:?}",
            resolved.layer_errors
        );
        let granted = resolved.agent_config(SessionPolicy::THIRD_PARTY, &NoConsent);
        log.record(&format!("{tag}: third-party grant"), &granted);
        assert_eq!(
            effective(&granted),
            (
                Some((ApprovalMode::Ask, "system".to_string())),
                Some((true, "system".to_string()))
            ),
            "the {tag} layer loosened the system file's values under a grant"
        );
        assert_eq!(
            states(&granted, tag),
            [
                (
                    "agent-config.dangerous-command-guard".to_string(),
                    refused.clone()
                ),
                (
                    "agent-config.permissions.approval-mode".to_string(),
                    refused.clone()
                ),
            ],
            "{tag}"
        );

        let own = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
        log.record(&format!("{tag}: no grant"), &own);
        assert_eq!(
            effective(&own),
            (
                Some((ApprovalMode::NeverAsk, tag.to_string())),
                Some((false, tag.to_string()))
            ),
            "{tag}: without a grant the invoking user's own values apply"
        );
    }
}
