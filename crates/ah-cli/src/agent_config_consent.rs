// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Consent for the security-critical `[agent-config]` values a repository or
//! workspace layer introduces (Shared Agent Configuration, SAC-M1;
//! `specs/Shared-Agent-Configuration/README.md` § Security).
//!
//! # Why this is wiring and not design
//!
//! The values are trust-tiered "exactly as `branch.post-create` is", so the
//! consent record is the one the `[branch]` lifecycle hooks and the
//! secret-shielding sources already use:
//! [`ah_local_db::hook_consent::HookConsentStore`], keyed by
//! `(hook_key, sha256(command_text), introducing_scope)`. Here the `hook_key`
//! is the value's dotted key (`agent-config.hooks.<id>`,
//! `agent-config.permissions.allow`, `agent-config.env.<NAME>`, …) and the
//! `command_text` is the value's canonical text, with the interpreter in front
//! for a hook's command string, so a changed value hashes differently and is
//! asked about again. The `introducing_scope` has the real path of the folder
//! that gives the value ([`ConsentTerms`]). No migration and no new table.
//!
//! The merge, the decision of which values need consent, and the third-party
//! grant's refusal are `ah_config_types::agent_config::resolve_agent_config`'s;
//! this module answers its consent questions from the store, records a grant
//! of consent, and renders the `ah config --explain-security` block.
//!
//! Prompting for consent at launch is SAC-M2's (the launch report); until a
//! value is consented it is withheld, fail-closed.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;

use ah_agents::agent_config::hooks::HookRuntime;
use ah_config_types::agent_config::{
    AgentConfigResolution, ConsentQuery, HookCommand, HookEntry, NoConsent, SecurityState,
    resolve_agent_config,
};
use ah_config_types::branch::visible;
use ah_config_types::policy_floor::SessionPolicy;
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_local_db::hook_consent::HookConsentStore;
use config_core::Scope;

use crate::rest_branch_cmd::ConsentFolders;

/// What a consent to a value of one configuration covers: the value's text as
/// it runs, and the folder that gives it.
pub struct ConsentTerms<'a> {
    folders: ConsentFolders<'a>,
    hook_runtime: HookRuntime,
}

impl<'a> ConsentTerms<'a> {
    /// The terms for values of the repository in the folder `repository` and of
    /// the workspace in the folder `workspace`, whose hooks run with
    /// `hook_runtime`.
    pub fn new(
        repository: Option<&'a Path>,
        workspace: Option<&'a Path>,
        hook_runtime: HookRuntime,
    ) -> Self {
        Self {
            folders: ConsentFolders::new(repository, workspace),
            hook_runtime,
        }
    }

    /// The terms of a loaded configuration.
    ///
    /// # Errors
    ///
    /// When a layer of the user or an administrator names no usable interpreter.
    pub fn of(config: &'a crate::config::ConfigResult) -> anyhow::Result<Self> {
        Ok(Self {
            folders: ConsentFolders::of(config),
            hook_runtime: crate::agent_config_launch::hook_runtime(config)?,
        })
    }

    /// How the hooks of a launch run.
    pub fn hook_runtime(&self) -> &HookRuntime {
        &self.hook_runtime
    }

    /// The text that a consent to `query` covers: the value's, with the
    /// interpreter's argument list in front for a hook's command string.
    fn text(&self, query: &ConsentQuery) -> String {
        match self.interpreter(query) {
            Some(interpreter) => format!("{interpreter} {}", query.text),
            None => query.text.clone(),
        }
    }

    /// [`Self::text`] on one line of characters that are shown.
    fn shown_text(&self, query: &ConsentQuery) -> String {
        let text = shown(&query.text);
        match self.interpreter(query) {
            Some(interpreter) => format!("{} {text}", visible(&interpreter)),
            None => text,
        }
    }

    /// The argument list of the interpreter that a hook's command string is
    /// given to, as JSON.
    fn interpreter(&self, query: &ConsentQuery) -> Option<String> {
        if !query.key.starts_with("agent-config.hooks.") {
            return None;
        }
        let entry: HookEntry = serde_json::from_str(&query.text).ok()?;
        match entry.command? {
            HookCommand::Shell(_) => {
                let interpreter = self.hook_runtime.shell_for(query.defined_by);
                Some(serde_json::json!(interpreter).to_string())
            }
            HookCommand::Argv(_) => None,
        }
    }

    /// The scope and the folder that a consent to `query` is stored under;
    /// `None` when the folder is not known.
    fn scope(&self, query: &ConsentQuery) -> Option<String> {
        self.folders.consent_scope(scope_of(query)?)
    }

    /// The question for `query`; `None` when the folder that gives the value is
    /// not known: then nothing is asked and the value is withheld.
    fn question(&self, query: &ConsentQuery) -> Option<String> {
        let folder = self.folders.folder(scope_of(query)?)?;
        Some(format!(
            "agent-config: the {} layer sets the security-critical value {}:\n    {}\n\
             The consent holds for this value in the folder {}.\n\
             A consent covers the text of the value, not a script that it runs.\n\
             Allow it for this and later sessions while it is unchanged? [y/N] ",
            query.scope,
            visible(&query.key),
            self.shown_text(query),
            visible(&serde_json::json!(folder).to_string())
        ))
    }
}

/// The scope whose folder gives the value of `query`: only a repository's and a
/// workspace's values are asked about.
fn scope_of(query: &ConsentQuery) -> Option<Scope> {
    [Scope::Repo, Scope::RepoUser, Scope::WorkspaceFile]
        .into_iter()
        .find(|scope| scope.policy_tag() == query.scope)
}

/// `text` on one line of characters that are shown. A JSON object or list keeps
/// its form; another text with an escape in it is written as a JSON string, so
/// that two texts that differ are shown differently.
fn shown(text: &str) -> String {
    let one_line = visible(text);
    let is_json = matches!(
        serde_json::from_str(text),
        Ok(serde_json::Value::Object(_) | serde_json::Value::Array(_))
    );
    if is_json || !one_line.contains('\\') {
        one_line
    } else {
        visible(&serde_json::json!(text).to_string())
    }
}

/// Ask the user, on the terminal, about each withheld value; record every
/// grant. Returns how many were granted.
pub(crate) async fn prompt_for_consent(
    pending: &[ConsentQuery],
    db: &ah_local_db::Database,
    terms: &ConsentTerms<'_>,
) -> anyhow::Result<usize> {
    use std::io::{BufRead as _, Write as _};

    let mut granted = 0;
    for query in pending {
        let Some(question) = terms.question(query) else {
            continue;
        };
        let mut stderr = std::io::stderr();
        write!(stderr, "{question}")?;
        stderr.flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        if matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
            record_consent(db, query, terms).await?;
            granted += 1;
        }
    }
    Ok(granted)
}

/// The answers the consent store gives to `queries`: the consented subset.
///
/// A query the store cannot answer counts as not consented, which withholds
/// the value — the fail-closed direction.
pub async fn consented(
    db: Option<&ah_local_db::Database>,
    queries: &[ConsentQuery],
    terms: &ConsentTerms<'_>,
) -> HashSet<ConsentQuery> {
    let mut answers = HashSet::new();
    let Some(db) = db else {
        return answers;
    };
    let store = HookConsentStore::new(db.pool());
    for query in queries {
        let Some(scope) = terms.scope(query) else {
            continue;
        };
        if let Ok(true) = store.is_consented(&query.key, &terms.text(query), &scope).await {
            answers.insert(query.clone());
        }
    }
    answers
}

/// Record the user's consent to one value, so the same text from the same
/// scope and folder is not asked about again.
///
/// # Errors
///
/// When the folder that gives the value is not known, and when the store fails.
pub async fn record_consent(
    db: &ah_local_db::Database,
    query: &ConsentQuery,
    terms: &ConsentTerms<'_>,
) -> anyhow::Result<()> {
    let scope = terms
        .scope(query)
        .ok_or_else(|| anyhow::anyhow!("the folder of {} is not known", visible(&query.key)))?;
    HookConsentStore::new(db.pool())
        .record_consent(&query.key, &terms.text(query), &scope)
        .await?;
    Ok(())
}

/// Resolve a task's `[agent-config]` over `layers` (lowest precedence first)
/// with the consent the store records: one resolution to learn the questions,
/// a lookup, and the resolution with the answers.
pub async fn resolve_with_store(
    layers: &[ConfigLayerView],
    session: SessionPolicy,
    db: Option<&ah_local_db::Database>,
    terms: &ConsentTerms<'_>,
) -> AgentConfigResolution {
    let first = resolve_agent_config(layers, session, &NoConsent);
    if first.consent_candidates.is_empty() {
        return first;
    }
    let answers = consented(db, &first.consent_candidates, terms).await;
    resolve_agent_config(layers, session, &answers)
}

/// The `ah config --explain-security` block for `[agent-config]`: every
/// security-critical value any layer set, the layer, and whether it applies —
/// trusted, narrowing, consented, withheld until consent, or refused under a
/// third-party grant. An environment variable is named without its value.
///
/// The section's per-key rows above this block are the policy floor's view of
/// the merged document; this block is the section's own resolution, which is
/// what the launch uses.
pub fn render_explain_security(
    resolution: &AgentConfigResolution,
    store_available: bool,
    terms: &ConsentTerms<'_>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "agent-config (Shared Agent Configuration) values:");
    if resolution.security.is_empty() && resolution.faults.is_empty() {
        let _ = writeln!(
            out,
            "  (no layer sets a security-critical agent-config value)"
        );
    }
    if !store_available && resolution.security.iter().any(|value| value.layer.is_untrusted()) {
        let _ = writeln!(
            out,
            "  consent store unavailable: every repository or workspace value is withheld"
        );
    }
    for value in &resolution.security {
        let shown =
            if value.key == ah_config_types::policy_floor::SecurityCriticalKey::AgentConfigEnv {
                String::new()
            } else {
                format!(" = {}", terms.shown_text(&value.consent))
            };
        let _ = writeln!(out, "  {}{shown}", visible(&value.item));
        let _ = writeln!(
            out,
            "    introducing scope: {}",
            visible(&value.layer.to_string())
        );
        let state = match &value.state {
            SecurityState::NeedsConsent if !store_available => {
                "consent: unknown (consent store unavailable) — withheld".to_string()
            }
            state => state.describe(),
        };
        let _ = writeln!(out, "    {state}");
    }
    for fault in &resolution.faults {
        let _ = writeln!(out, "  NOT LOADED: {}", visible(&fault.to_string()));
    }
    out
}

#[cfg(test)]
mod tests {
    //! The consent lookup through the real `HookConsentStore` (in-memory
    //! database) and the real configuration loader over files in a temporary
    //! directory. No mocks.

    use super::*;
    use ah_config_types::policy_floor::ConfigScopeTier;

    fn write(root: &std::path::Path, relative: &str, body: &str) -> std::path::PathBuf {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, body).expect("write");
        path
    }

    /// SAC-M1: a repository `allow` rule is withheld until the store holds
    /// consent for its exact text, and the `--explain-security` block says so.
    #[tokio::test]
    async fn sac_m1_agent_config_consent_reads_the_branch_hook_consent_store() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = config_core::paths::Paths {
            system: write(temp.path(), "system.toml", ""),
            user: write(
                temp.path(),
                "user.toml",
                "[agent-config.permissions]\nallow = [\"read\"]\n",
            ),
            repo: Some(write(
                temp.path(),
                "repo/.agents/config.toml",
                "[agent-config.permissions]\nallow = [\"shell(git push*)\"]\ndeny = [\"read(**/.env)\"]\n\
                 [agent-config.env]\nAPI_BASE = \"https://example.invalid\"\n",
            )),
            repo_user: None,
            cli_config: None,
        };
        let resolved = config_core::load_all(&paths, None).expect("load");
        let layers = resolved.layer_views();
        let db = ah_local_db::Database::open_in_memory().await.expect("in-memory database");
        let repository = temp.path().join("repo");
        let terms = &ConsentTerms::new(Some(&repository), None, HookRuntime::default());

        let config =
            resolve_with_store(&layers, SessionPolicy::UNRESTRICTED, Some(&db), terms).await;
        let allow: Vec<_> =
            config.permissions.allow.iter().map(|rule| rule.value.as_str()).collect();
        assert_eq!(allow, ["read"]);
        let report = render_explain_security(&config, true, terms);
        assert!(
            report.contains("  agent-config.permissions.allow = shell(git push*)\n    introducing scope: repo layer"),
            "{report}"
        );
        assert!(report.contains("consent: NOT GRANTED"), "{report}");
        assert!(
            !report.contains("example.invalid"),
            "an env value is never printed: {report}"
        );

        let query = config
            .pending_consent()
            .find(|query| query.key == "agent-config.permissions.allow")
            .cloned()
            .expect("the allow rule asks for consent");
        record_consent(&db, &query, terms).await.expect("record");
        let config =
            resolve_with_store(&layers, SessionPolicy::UNRESTRICTED, Some(&db), terms).await;
        let allow: Vec<_> =
            config.permissions.allow.iter().map(|rule| rule.value.as_str()).collect();
        assert_eq!(allow, ["read", "shell(git push*)"]);
        assert!(!config.env.contains_key("API_BASE"), "consent is per value");
        let report = render_explain_security(&config, true, terms);
        assert!(report.contains("consent: GRANTED"), "{report}");

        // Without a store nothing from the repository applies.
        let config = resolve_with_store(&layers, SessionPolicy::UNRESTRICTED, None, terms).await;
        assert_eq!(config.permissions.allow.len(), 1);
        assert!(
            render_explain_security(&config, false, terms).contains("consent store unavailable")
        );
    }

    fn query(key: &str, text: &str, defined_by: ConfigScopeTier) -> ConsentQuery {
        ConsentQuery {
            key: key.to_string(),
            text: text.to_string(),
            scope: "repo".to_string(),
            defined_by,
        }
    }

    fn runtime(repositorys: &str) -> HookRuntime {
        HookRuntime {
            ah_program: "ah".to_string(),
            command_shell: vec![repositorys.to_string(), "-c".to_string()],
            own_command_shell: vec!["own-sh".to_string(), "-c".to_string()],
        }
    }

    fn terms(folder: &Path) -> ConsentTerms<'_> {
        ConsentTerms::new(Some(folder), None, runtime("sh"))
    }

    const HOOK: &str = r#"{"id":"h","command":"a"}"#;

    /// A consent holds for one value under one interpreter in one folder,
    /// whatever path leads to it. A record without a folder is none.
    #[tokio::test]
    async fn a_consent_holds_for_a_value_its_interpreter_and_its_folder() {
        let dir = tempfile::tempdir().expect("a directory");
        let (one, other) = (dir.path().join("one"), dir.path().join("other"));
        for folder in [&one, &other] {
            std::fs::create_dir(folder).expect("a folder");
        }
        let db = ah_local_db::Database::open_in_memory().await.expect("in-memory database");
        let hook = query("agent-config.hooks.h", HOOK, ConfigScopeTier::Untrusted);
        let rule = query(
            "agent-config.permissions.allow",
            "read",
            ConfigScopeTier::Untrusted,
        );
        let queries = [hook.clone(), rule.clone()];
        let both: HashSet<ConsentQuery> = queries.iter().cloned().collect();

        let store = HookConsentStore::new(db.pool());
        for text in [HOOK.to_string(), terms(&one).text(&hook)] {
            store.record_consent(&hook.key, &text, "repo").await.expect("a record");
        }
        store.record_consent(&rule.key, &rule.text, "repo").await.expect("a record");
        assert!(consented(Some(&db), &queries, &terms(&one)).await.is_empty());

        for query in &queries {
            record_consent(&db, query, &terms(&one)).await.expect("record");
        }
        assert_eq!(consented(Some(&db), &queries, &terms(&one)).await, both);
        assert!(consented(Some(&db), &queries, &terms(&other)).await.is_empty());
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&one, &link).expect("a link");
            assert_eq!(consented(Some(&db), &queries, &terms(&link)).await, both);
        }

        let changed = ConsentTerms::new(Some(&one), None, runtime("bash"));
        assert_eq!(
            consented(Some(&db), &queries, &changed).await,
            HashSet::from([rule])
        );
    }

    /// Without a known folder there is no question, no answer and no record.
    #[tokio::test]
    async fn without_a_folder_nothing_is_asked() {
        let db = ah_local_db::Database::open_in_memory().await.expect("in-memory database");
        let query = query(
            "agent-config.permissions.allow",
            "read",
            ConfigScopeTier::Untrusted,
        );
        let dir = tempfile::tempdir().expect("a directory");
        let absent = dir.path().join("absent");
        for folder in [None, Some(absent.as_path())] {
            let terms = ConsentTerms::new(folder, None, HookRuntime::default());
            assert_eq!(terms.question(&query), None);
            assert!(record_consent(&db, &query, &terms).await.is_err());
            assert!(consented(Some(&db), std::slice::from_ref(&query), &terms).await.is_empty());
        }
    }

    /// The question has the value on one line with every character shown, the
    /// interpreter that runs a hook's string, and the folder.
    #[test]
    fn a_question_shows_the_value_its_interpreter_and_its_folder() {
        let dir = tempfile::tempdir().expect("a directory");
        let folder = dunce::canonicalize(dir.path()).expect("the real path");
        let terms = terms(dir.path());
        let list = r#"{"id":"h","command":["a"]}"#;
        for (key, text, defined_by, shown) in [
            (
                "agent-config.hooks.h",
                HOOK,
                ConfigScopeTier::Untrusted,
                format!(r#"["sh","-c"] {HOOK}"#),
            ),
            (
                "agent-config.hooks.h",
                HOOK,
                ConfigScopeTier::Configured,
                format!(r#"["own-sh","-c"] {HOOK}"#),
            ),
            (
                "agent-config.hooks.h",
                list,
                ConfigScopeTier::Untrusted,
                list.to_string(),
            ),
            (
                "agent-config.env.A",
                "A=b",
                ConfigScopeTier::Untrusted,
                "A=b".to_string(),
            ),
            (
                "agent-config.commands.c.prompt",
                "a\nb\u{202e}",
                ConfigScopeTier::Untrusted,
                r#""a\nb\u202e""#.to_string(),
            ),
            (
                "agent-config.commands.c.prompt",
                r"a\nb",
                ConfigScopeTier::Untrusted,
                r#""a\\nb""#.to_string(),
            ),
        ] {
            let question = terms.question(&query(key, text, defined_by)).expect("a question");
            let lines: Vec<&str> = question.lines().collect();
            assert_eq!(
                lines[..4],
                [
                    format!("agent-config: the repo layer sets the security-critical value {key}:"),
                    format!("    {shown}"),
                    format!(
                        "The consent holds for this value in the folder {}.",
                        serde_json::json!(folder)
                    ),
                    "A consent covers the text of the value, not a script that it runs."
                        .to_string(),
                ]
            );
            assert_eq!(lines.len(), 5, "{question}");
        }
        let key = "agent-config.hooks.h\u{202e}";
        let question = terms.question(&query(key, HOOK, ConfigScopeTier::Untrusted));
        let question = question.expect("a question");
        assert!(
            question.contains(r"value agent-config.hooks.h\u202e:"),
            "{question}"
        );
    }
}
