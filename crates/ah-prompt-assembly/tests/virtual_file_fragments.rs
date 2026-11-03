// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A `[[prompt_fragments]]` `path` that names an admin `ah-db://` virtual file
//! (`specs/Extensions.md` § "`[[prompt_fragments]]`") is read from the
//! virtual-files store at the session's scope and assembled like a fragment
//! file; a launch path without an organization context, and a virtual file that
//! does not exist, refuse assembly instead of dropping the fragment.
//!
//! Real boundaries throughout: the Extension is a real directory captured as an
//! install captures it, the virtual file is written to and read from a real
//! (in-memory) SQLite `config_files` table through `ConfigFilesStore` and the
//! shared file-reference resolver, and the base and role prompts are the real
//! ah-lib assets.
//!
//! # Mocks
//!
//! None.
//!
//! Each test writes its log under `target/test-logs/ah-prompt-assembly/` and
//! names it only on failure.

#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_domain_types::AgentSoftware;
use ah_lib_loader::AhLib;
use ah_local_db::connection::Database;
use ah_local_db::{ConfigFilesStore, FileScope, NewConfigFile};
use ah_prompt_assembly::virtual_files::ScopeContext;
use ah_prompt_assembly::{
    AssemblyExtension, AssemblyRequest, PromptSnapshot, assemble, resolve_virtual_fragments,
};
use ah_workflows::prompt_program::PromptProgramRuntime;
use serde_json::json;

const ORG: &str = "00000000-0000-0000-0000-000000000000";
const TEAM: &str = "team-ep2";
const ORG_FILE: &str = "ah-db://$org/prompts/guidance.md";
const TEAM_FILE: &str = "ah-db://$team/prompts/team-guidance.md";

/// A per-test log, named on failure.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-prompt-assembly");
        fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// An Extension whose two role fragments are an org and a team virtual file.
fn write_extension(dir: &Path) {
    fs::create_dir_all(dir).expect("extension dir");
    fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"org-guidance\"\nversion = \"1.0.0\"\ndescription = \"EP2 fixture\"\n\n\
             [[prompt_fragments]]\nid = \"org\"\ntarget = \"role\"\norder = 1\npath = \"{ORG_FILE}\"\n\n\
             [[prompt_fragments]]\nid = \"team\"\ntarget = \"role\"\norder = 2\npath = \"{TEAM_FILE}\"\n"
        ),
    )
    .expect("write the manifest");
}

async fn seed(db: &Database, scope: FileScope, scope_key: &str, name: &str, content: &str) {
    ConfigFilesStore::new(db.pool())
        .upsert_file(
            ORG,
            &NewConfigFile {
                scope,
                scope_key: scope_key.to_string(),
                name: name.to_string(),
                content: content.to_string(),
                content_type: None,
                updated_by: Some("admin".to_string()),
            },
        )
        .await
        .expect("write the virtual file");
}

fn assemble_with(
    extension: &AssemblyExtension,
    ah_lib: &AhLib,
    virtual_files: Option<&BTreeMap<String, String>>,
) -> anyhow::Result<PromptSnapshot> {
    let runtime = PromptProgramRuntime::of_current_process();
    assemble(&AssemblyRequest {
        role: "reviewer",
        agent: AgentSoftware::Claude,
        config: &json!({}),
        extensions: std::slice::from_ref(extension),
        task_extensions: Vec::new(),
        per_task_options: &BTreeMap::new(),
        role_selections: &BTreeMap::new(),
        config_origin: &|_| None,
        ah_lib,
        runtime: &runtime,
        virtual_files,
    })
}

/// An org and a team virtual file are read at the session's scope and
/// assembled in fragment order; the snapshot records what was read, so a
/// sub-session inherits it. A launch path with no organization context
/// (`virtual_files: None`) is refused naming the route that resolves the file,
/// and a scope that holds no such file (a session with no team) is refused
/// naming the missing file.
///
/// @tag ah-prompt-assembly
/// @tag enabled-practices
/// @tag integration
#[tokio::test]
async fn test_ah_db_fragments_resolve_at_the_session_scope_and_refuse_without_one() {
    let mut log =
        TestLog::new("test_ah_db_fragments_resolve_at_the_session_scope_and_refuse_without_one");
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("org-guidance");
    write_extension(&dir);
    let extension =
        AssemblyExtension::load(&dir, BTreeMap::new(), "fixture").expect("load the Extension");
    let ah_lib = AhLib::default();

    let db = Database::open_in_memory().await.expect("open the database");
    seed(
        &db,
        FileScope::Org,
        "",
        "prompts/guidance.md",
        "## Org guidance (EP2-VIRTUAL-ORG)\n\nCite the org policy.\n",
    )
    .await;
    seed(
        &db,
        FileScope::Team,
        TEAM,
        "prompts/team-guidance.md",
        "## Team guidance (EP2-VIRTUAL-TEAM)\n\nAsk the team lead.\n",
    )
    .await;

    // Read at a scope with a team: both files.
    let files = resolve_virtual_fragments(
        [&extension],
        db.pool(),
        ScopeContext {
            org_id: ORG.to_string(),
            team_key: Some(TEAM.to_string()),
            workspace_key: None,
            repo_key: None,
        },
        &ah_lib,
    )
    .await
    .expect("read the virtual files");
    log.record(format!("files: {files:?}"));
    assert_eq!(
        files.keys().cloned().collect::<Vec<_>>(),
        vec![ORG_FILE.to_string(), TEAM_FILE.to_string()]
    );
    let snapshot =
        assemble_with(&extension, &ah_lib, Some(&files)).expect("assembly reads the files");
    log.record(&snapshot.system_text);
    let org_at = snapshot.system_text.find("EP2-VIRTUAL-ORG").expect("the org file is assembled");
    let team_at = snapshot
        .system_text
        .find("EP2-VIRTUAL-TEAM")
        .expect("the team file is assembled");
    assert!(org_at < team_at, "fragment order holds");
    assert_eq!(
        snapshot.extensions[0].fragments,
        vec!["org".to_string(), "team".to_string()]
    );
    assert_eq!(
        snapshot.virtual_files, files,
        "the snapshot records what was read"
    );
    let round_trip = PromptSnapshot::from_json(&snapshot.to_json().expect("json")).expect("parse");
    assert_eq!(round_trip.virtual_files, files);

    // No organization context: refused, naming the file and the route.
    let error = assemble_with(&extension, &ah_lib, None)
        .expect_err("a launch with no organization context cannot read a virtual file");
    let error = format!("{error:#}");
    log.record(&error);
    assert!(
        error.contains(ORG_FILE) && error.contains("--server"),
        "{error}"
    );

    // A session with no team: the `$team` file is absent at its scope, and
    // assembly refuses rather than dropping that fragment.
    let teamless =
        resolve_virtual_fragments([&extension], db.pool(), ScopeContext::for_org(ORG), &ah_lib)
            .await
            .expect("read the virtual files");
    assert!(teamless.contains_key(ORG_FILE) && !teamless.contains_key(TEAM_FILE));
    let error = assemble_with(&extension, &ah_lib, Some(&teamless))
        .expect_err("a missing virtual file refuses assembly");
    let error = format!("{error:#}");
    log.record(&error);
    assert!(
        error.contains(TEAM_FILE) && error.contains("does not exist"),
        "{error}"
    );
}
