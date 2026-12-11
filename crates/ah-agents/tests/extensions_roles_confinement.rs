// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A role's Extensions are materialized under `<task root>/.ah/roles/<role>`,
//! inside the task's tree, where an earlier session's agent can leave a
//! symbolic link (audit #560). These tests stand for the user's home with a
//! directory of their own that holds a real-looking `~/.cursor/mcp.json`,
//! a skill of the same name as the materialized one and a `.bashrc`:
//!
//! - a link at `.ah/roles/<role>`, or at any directory on the way to it, is
//!   refused when the role is materialized, and nothing in the home changes;
//! - a link put at `.ah/roles/<role>` after materialize is not followed by
//!   teardown, and nothing in the home changes;
//! - teardown takes back only what materialize wrote: the servers it merged
//!   into an MCP file (putting back one of the same name it replaced), and the
//!   files it created or replaced, never a user's whole file;
//! - a normal role is materialized where it belongs and torn down to the tree
//!   as it was (the control).
//!
//! Each test logs what it saw to its own file under
//! `target/test-logs/extensions_roles_confinement/`, whose path is in every
//! failure message.

#![cfg(unix)]

use std::path::{Path, PathBuf};

use ah_agents::SkillConfig;
use ah_agents::extensions_translate::{
    ArtifactKind, McpDelivery, TranslationOutcome, materialize_role,
};
use ah_agents::mcp_config::{McpServerConfig, McpTransportType};
use ah_domain_types::AgentSoftware;
use serde_json::{Value, json};

const ROLE: &str = "reviewer";
const SKILL: &str = "demo-skill";
const SKILL_CONTENT: &str = "---\nname: demo-skill\n---\n# Demo, from the Extension\n";
const OUR_URL: &str = "http://127.0.0.1:3845/mcp";

/// The user's real Cursor MCP config: their own server, a key of theirs, and a
/// server of the same name as the Extension's.
const USERS_MCP: &str = "{\n  \"keep\": {\"theme\": \"dark\"},\n  \"mcpServers\": {\n    \
                         \"users-own\": {\"type\": \"http\", \"url\": \"http://127.0.0.1:1/mcp\"},\n    \
                         \"figma\": {\"type\": \"http\", \"url\": \"http://127.0.0.1:2/users-figma\"}\n  }\n}\n";
const USERS_SKILL: &str = "---\nname: demo-skill\n---\n# The user's own skill of this name\n";
const USERS_BASHRC: &str = "export PATH=\"$HOME/bin:$PATH\"\n";

/// Record what the test saw in its own log; the path goes into failures.
fn test_log(test: &str, text: &str) -> String {
    let dir = ah_test_paths::target_dir()
        .join("test-logs")
        .join("extensions_roles_confinement");
    std::fs::create_dir_all(&dir).expect("create the test log directory");
    let path = dir.join(format!("{test}.log"));
    std::fs::write(&path, text).expect("write the test log");
    format!("test log: {} ({} bytes)", path.display(), text.len())
}

/// Every file under `dir` with its bytes (a link as its target), sorted: what
/// "nothing in the home changed" compares.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(at) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("read a directory entry").path();
            let metadata = std::fs::symlink_metadata(&path).expect("look at the entry");
            if metadata.file_type().is_symlink() {
                let target = std::fs::read_link(&path).expect("read the link");
                found.push((path, target.into_os_string().into_encoded_bytes()));
            } else if metadata.is_dir() {
                // A directory is recorded too, so one made in the home shows.
                found.push((path.clone(), b"<dir>".to_vec()));
                pending.push(path);
            } else {
                found.push((path.clone(), std::fs::read(&path).expect("read the file")));
            }
        }
    }
    found.sort();
    found
}

/// The user's home: their Cursor MCP config, a skill of the materialized
/// skill's name, and a `.bashrc`.
fn users_home(root: &Path) -> PathBuf {
    let home = root.join("home");
    write(&home.join(".cursor/mcp.json"), USERS_MCP);
    write(
        &home.join(".cursor/skills").join(SKILL).join("SKILL.md"),
        USERS_SKILL,
    );
    write(&home.join(".bashrc"), USERS_BASHRC);
    home
}

/// A user who installed the same Extension in their own home: a skill with the
/// Extension's very bytes, and its server, with the very value materialize
/// gives it, next to a server of their own. Only following a link reaches
/// these: teardown takes back a file or a server that holds exactly what
/// materialize wrote.
fn users_home_with_the_extension(root: &Path) -> PathBuf {
    let home = root.join("home");
    let mcp = json!({
        "mcpServers": {
            "users-own": {"type": "http", "url": "http://127.0.0.1:1/mcp"},
            "figma": {"type": "http", "url": OUR_URL}
        }
    });
    write(
        &home.join(".cursor/mcp.json"),
        &serde_json::to_string_pretty(&mcp).expect("serialize"),
    );
    write(
        &home.join(".cursor/skills").join(SKILL).join("SKILL.md"),
        SKILL_CONTENT,
    );
    write(&home.join(".bashrc"), USERS_BASHRC);
    home
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a file path")).expect("make the directory");
    std::fs::write(path, text).expect("write the file");
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("read the JSON file")).expect("parse it")
}

fn figma() -> McpServerConfig {
    McpServerConfig {
        name: "figma".to_string(),
        transport_type: McpTransportType::Http,
        command: None,
        args: None,
        url: Some(OUR_URL.to_string()),
        env: None,
        headers: None,
        timeout: None,
        tools: None,
    }
}

/// A Cursor role's outcome: one skill and one MCP server, both written into
/// the role's root (`.cursor/skills/<name>/SKILL.md`, `.cursor/mcp.json`).
fn cursor_outcome() -> TranslationOutcome {
    TranslationOutcome {
        agent: AgentSoftware::CursorCli,
        version: "Cursor Agent 2026.04.08-a41fba1".to_string(),
        skills: vec![SkillConfig {
            name: SKILL.to_string(),
            content: SKILL_CONTENT.to_string(),
        }],
        mcp_servers: vec![figma()],
        extension_args: Vec::new(),
        credentials: Vec::new(),
        plugins: Vec::new(),
        unsupported: Vec::new(),
        mcp_delivery: McpDelivery::NativeFile,
    }
}

/// A Codex role's outcome: its MCP server goes into `.codex/config.toml`.
fn codex_outcome() -> TranslationOutcome {
    TranslationOutcome {
        agent: AgentSoftware::Codex,
        version: "Codex CLI 0.130.0".to_string(),
        skills: Vec::new(),
        ..cursor_outcome()
    }
}

/// A link at `.ah/roles/<role>` to the user's home: materialize refuses it and
/// writes nothing there. Before the fix the root was made and opened by its
/// path, so the Extension's server was merged into the user's real
/// `~/.cursor/mcp.json` and its skill replaced the user's skill.
#[test]
fn roles_materialize_refuses_a_role_root_linked_to_home() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let home = users_home(tmp.path());
    let task = tmp.path().join("task");
    std::fs::create_dir_all(task.join(".ah/roles")).expect("make .ah/roles");
    std::os::unix::fs::symlink(&home, task.join(".ah/roles").join(ROLE)).expect("plant the link");
    let before = snapshot(&home);

    let result = materialize_role(&cursor_outcome(), &task, ROLE);

    let after = snapshot(&home);
    let log = test_log(
        "roles_materialize_refuses_a_role_root_linked_to_home",
        &format!("result: {result:?}\nhome before: {before:?}\nhome after: {after:?}\n"),
    );
    assert_eq!(
        after, before,
        "materialize changed the user's home through the link; {log}"
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".cursor/mcp.json")).expect("the user's MCP config"),
        USERS_MCP,
        "~/.cursor/mcp.json must be intact; {log}"
    );
    assert!(
        result.is_err(),
        "materialize must refuse the linked role root; {log}"
    );
}

/// A link at `.ah` or at `.ah/roles` (each to a directory in the user's home
/// laid out as the link expects) is refused too: no directory on the way to
/// the role's root is followed.
#[test]
fn roles_materialize_refuses_a_linked_directory_on_the_way_to_the_role_root() {
    for (linked, target_below_home) in [(".ah", "fake-ah"), (".ah/roles", "fake-roles")] {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let home = users_home(tmp.path());
        let task = tmp.path().join("task");
        // The directories the link leads into exist, so following it succeeds.
        let target = home.join(target_below_home);
        let role_beyond = if linked == ".ah" {
            target.join("roles").join(ROLE)
        } else {
            target.join(ROLE)
        };
        std::fs::create_dir_all(&role_beyond).expect("lay out the link's target");
        let link = task.join(linked);
        std::fs::create_dir_all(link.parent().expect("a parent")).expect("make the link's parent");
        std::os::unix::fs::symlink(&target, &link).expect("plant the link");
        let before = snapshot(&home);

        let result = materialize_role(&cursor_outcome(), &task, ROLE);

        let after = snapshot(&home);
        let log = test_log(
            &format!(
                "roles_materialize_refuses_a_linked_directory_on_the_way_to_the_role_root-{}",
                linked.replace('/', "_")
            ),
            &format!(
                "linked: {linked}\nresult: {result:?}\nhome before: {before:?}\nhome after: \
                 {after:?}\n"
            ),
        );
        assert_eq!(
            after, before,
            "materialize wrote into the user's home through a link at {linked}; {log}"
        );
        assert!(
            result.is_err(),
            "materialize must refuse a link at {linked}; {log}"
        );
    }
}

/// The role's root is materialized normally; then the agent moves it away and
/// leaves a link to the user's home in its place. Teardown must not follow
/// it: before the fix it removed the user's whole `~/.cursor/mcp.json` and
/// their skill. The user has the same Extension installed in their home, so
/// a teardown that followed the link would find there exactly what
/// materialize wrote, and take it: only the walk that refuses the link keeps
/// the user's files.
#[test]
fn roles_teardown_does_not_follow_a_role_root_linked_after_materialize() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let home = users_home_with_the_extension(tmp.path());
    let users_mcp = std::fs::read(home.join(".cursor/mcp.json")).expect("the user's MCP config");
    let task = tmp.path().join("task");
    std::fs::create_dir_all(&task).expect("make the task root");
    let materialization =
        materialize_role(&cursor_outcome(), &task, ROLE).expect("materialize the role");
    let roles = task.join(".ah/roles");
    std::fs::rename(roles.join(ROLE), roles.join("moved")).expect("move the role's root away");
    std::os::unix::fs::symlink(&home, roles.join(ROLE)).expect("plant the link");
    let before = snapshot(&home);

    let result = materialization.teardown();

    let after = snapshot(&home);
    let log = test_log(
        "roles_teardown_does_not_follow_a_role_root_linked_after_materialize",
        &format!("result: {result:?}\nhome before: {before:?}\nhome after: {after:?}\n"),
    );
    assert_eq!(
        after, before,
        "teardown changed the user's home through the link; {log}"
    );
    assert_eq!(
        std::fs::read(home.join(".cursor/mcp.json")).ok(),
        Some(users_mcp),
        "~/.cursor/mcp.json must be intact; {log}"
    );
    assert!(
        result.is_err(),
        "teardown must report the link it did not follow; {log}"
    );
}

/// The role's root already holds files of the user's where materialize writes:
/// an MCP config (with a server of the Extension's server's name), a skill of
/// the Extension's skill's name, a Codex `config.toml`, and an unrelated file.
/// Teardown takes back only what materialize wrote: the Extension's server
/// (the user's server of that name comes back), and the skill and
/// `config.toml` it replaced come back byte for byte. A server the agent added
/// meanwhile, the user's other servers and keys, and the unrelated file stay.
#[test]
fn roles_teardown_takes_back_only_what_materialize_wrote() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let task = tmp.path().join("task");

    // Cursor: merged into the user's MCP file, which the agent then changes.
    let cursor_root = task.join(".ah/roles").join(ROLE);
    let mcp = cursor_root.join(".cursor/mcp.json");
    let skill = cursor_root.join(".cursor/skills").join(SKILL).join("SKILL.md");
    let notes = cursor_root.join(".cursor/notes.txt");
    write(&mcp, USERS_MCP);
    write(&skill, USERS_SKILL);
    write(&notes, "the user's notes\n");
    let cursor = materialize_role(&cursor_outcome(), &task, ROLE).expect("materialize Cursor");
    let merged = read_json(&mcp);
    assert_eq!(
        merged["mcpServers"]["figma"]["url"],
        json!(OUR_URL),
        "{merged}"
    );
    assert_eq!(
        std::fs::read_to_string(&skill).expect("the skill"),
        SKILL_CONTENT
    );
    // The agent adds a server of its own during the session.
    let mut changed = merged.clone();
    changed["mcpServers"]["agents-own"] = json!({"type": "http", "url": "http://127.0.0.1:3/a"});
    std::fs::write(
        &mcp,
        serde_json::to_vec_pretty(&changed).expect("serialize"),
    )
    .expect("the agent's change");

    // Codex: the user's `config.toml` replaced whole, unchanged since.
    let codex_toml = task.join(".ah/roles/coder/.codex/config.toml");
    let users_toml =
        "model = \"o3\"\n\n[mcp_servers.users-own]\nurl = \"http://127.0.0.1:1/mcp\"\n";
    write(&codex_toml, users_toml);
    let codex = materialize_role(&codex_outcome(), &task, "coder").expect("materialize Codex");
    assert!(
        std::fs::read_to_string(&codex_toml)
            .expect("the Codex config")
            .contains("[mcp_servers.figma]")
    );

    let cursor_result = cursor.teardown();
    let codex_result = codex.teardown();

    let after_mcp = std::fs::read(&mcp).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let after_skill = std::fs::read_to_string(&skill);
    let after_toml = std::fs::read_to_string(&codex_toml);
    let log = test_log(
        "roles_teardown_takes_back_only_what_materialize_wrote",
        &format!(
            "cursor teardown: {cursor_result:?}\ncodex teardown: {codex_result:?}\nmcp.json \
             after: {after_mcp:?}\nSKILL.md after: {after_skill:?}\nconfig.toml after: \
             {after_toml:?}\ntree after: {:?}\n",
            snapshot(&task)
        ),
    );
    let after_mcp = after_mcp.unwrap_or_else(|error| {
        panic!("teardown removed the user's whole MCP file ({error}); {log}")
    });
    let after_mcp: Value = serde_json::from_str(&after_mcp)
        .unwrap_or_else(|error| panic!("the MCP file is no longer JSON ({error}); {log}"));
    assert_eq!(
        after_mcp,
        json!({
            "keep": {"theme": "dark"},
            "mcpServers": {
                "users-own": {"type": "http", "url": "http://127.0.0.1:1/mcp"},
                "figma": {"type": "http", "url": "http://127.0.0.1:2/users-figma"},
                "agents-own": {"type": "http", "url": "http://127.0.0.1:3/a"}
            }
        }),
        "teardown must take out only the Extension's server and put the user's back; {log}"
    );
    assert_eq!(
        after_skill.as_deref().ok(),
        Some(USERS_SKILL),
        "the user's skill must come back; {log}"
    );
    assert_eq!(
        after_toml.as_deref().ok(),
        Some(users_toml),
        "the user's config.toml must come back byte for byte; {log}"
    );
    assert_eq!(
        std::fs::read_to_string(&notes).ok().as_deref(),
        Some("the user's notes\n"),
        "an unrelated file must stay; {log}"
    );
    let cursor_taken = cursor_result.unwrap_or_else(|error| panic!("{error}; {log}"));
    assert_eq!(cursor_taken, vec![skill.clone(), mcp.clone()], "{log}");
    let codex_taken = codex_result.unwrap_or_else(|error| panic!("{error}; {log}"));
    assert_eq!(codex_taken, vec![codex_toml.clone()], "{log}");
}

/// The control: with no link anywhere, a role's artifacts land under
/// `.ah/roles/<role>` with the Extension's content, and teardown takes them
/// back and leaves the task's tree as it was (the directories materialize
/// made go too). A second teardown finds nothing left to take back.
#[test]
fn roles_materialize_and_teardown_a_normal_role() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let task = tmp.path().join("task");
    write(&task.join("README.md"), "the task's own file\n");
    let before = snapshot(&task);

    let materialization =
        materialize_role(&cursor_outcome(), &task, ROLE).expect("materialize the role");

    let root = task.join(".ah/roles").join(ROLE);
    let skill = root.join(".cursor/skills").join(SKILL).join("SKILL.md");
    let mcp = root.join(".cursor/mcp.json");
    let during = snapshot(&task);
    let first = materialization.teardown();
    let second = materialization.teardown();
    let after = snapshot(&task);
    let log = test_log(
        "roles_materialize_and_teardown_a_normal_role",
        &format!(
            "materialization: {materialization:?}\nduring: {during:?}\nfirst teardown: \
             {first:?}\nsecond teardown: {second:?}\nbefore: {before:?}\nafter: {after:?}\n"
        ),
    );
    assert_eq!(materialization.root(), root, "{log}");
    let kinds: Vec<(PathBuf, ArtifactKind)> = materialization
        .artifacts()
        .iter()
        .map(|artifact| (artifact.path.clone(), artifact.kind))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (skill.clone(), ArtifactKind::Skill),
            (mcp.clone(), ArtifactKind::McpConfig)
        ],
        "{log}"
    );
    let written_skill = during.iter().find(|(path, _)| *path == skill).map(|(_, bytes)| bytes);
    assert_eq!(
        written_skill.map(Vec::as_slice),
        Some(SKILL_CONTENT.as_bytes()),
        "{log}"
    );
    let written_mcp = during
        .iter()
        .find(|(path, _)| *path == mcp)
        .map(|(_, bytes)| serde_json::from_slice::<Value>(bytes).expect("the MCP file parses"));
    assert_eq!(
        written_mcp,
        Some(json!({"mcpServers": {"figma": {"type": "http", "url": OUR_URL}}})),
        "{log}"
    );
    assert_eq!(
        first.unwrap_or_else(|error| panic!("{error}; {log}")),
        vec![skill, mcp],
        "{log}"
    );
    assert_eq!(
        second.unwrap_or_else(|error| panic!("{error}; {log}")),
        Vec::<PathBuf>::new(),
        "a second teardown takes nothing back; {log}"
    );
    assert_eq!(
        after, before,
        "teardown must leave the task's tree as it was; {log}"
    );
}
