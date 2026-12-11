// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::*;
use crate::agent_harbor_state::agent_harbor_sensitive_paths;

const PROFILE: &str = r"C:\Users\u";
const LOCAL: &str = r"C:\Users\u\AppData\Local";
const ROAMING: &str = r"C:\Users\u\AppData\Roaming";

fn windows_env(extra: &[(&str, &str)]) -> HashMap<String, OsString> {
    let mut env: HashMap<String, OsString> = [
        ("USERPROFILE", PROFILE),
        ("LOCALAPPDATA", LOCAL),
        ("APPDATA", ROAMING),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_string(), OsString::from(v)))
    .collect();
    for (k, v) in extra {
        env.insert((*k).to_string(), OsString::from(v));
    }
    env
}

fn plan_for(
    env: &HashMap<String, OsString>,
    grants: &[PathBuf],
    workload_home: Option<&Path>,
) -> WindowsHidePlan {
    let lookup = |key: &str| env.get(key).cloned();
    let sensitive = agent_harbor_sensitive_paths(StatePlatform::Windows, &lookup);
    windows_hide_plan(
        &lookup,
        WindowsHideLaunch {
            sensitive_paths: &sensitive,
            read_write_grants: grants,
            workload_home,
        },
    )
}

fn covered(plan: &WindowsHidePlan, path: &str) -> bool {
    let path = Path::new(path);
    plan.hidden.iter().any(|h| same_path(h, path) || strictly_inside(path, h))
}

fn p(text: &str) -> PathBuf {
    PathBuf::from(text)
}

/// The state Agent Harbor keeps on Windows without naming it in the entry
/// list (audit #699: voice captures, database backups, the LLM proxy's
/// device token, the hub and server keys, other sessions' secrets) is hidden
/// because each state root is hidden whole.
///
/// Falsified by dropping the state-root loop of `windows_hide_plan` (only the
/// entry list remains): the voice capture, the backup and the session secret
/// below are then reachable.
#[test]
fn every_state_root_is_hidden_whole() {
    let plan = plan_for(&windows_env(&[]), &[], None);
    for root in [
        r"C:\Users\u\AppData\Local\agent-harbor",
        r"C:\Users\u\AppData\Roaming\agent-harbor",
        r"C:\Users\u\.local\state\agent-harbor",
    ] {
        assert!(
            plan.hidden_roots.iter().any(|r| same_path(r, Path::new(root))),
            "{root} is not hidden whole: {plan:?}"
        );
    }
    for path in [
        r"C:\Users\u\AppData\Local\agent-harbor\voice-captures\mic-1-2.wav",
        r"C:\Users\u\AppData\Roaming\agent-harbor\daemon.sqlite",
        r"C:\Users\u\AppData\Roaming\agent-harbor\daemon.sqlite.pre-migration-1",
        r"C:\Users\u\AppData\Roaming\agent-harbor\session-secrets\other\mcp.json",
        r"C:\Users\u\AppData\Roaming\agent-harbor\credentials\keys\acct\claude.json",
        r"C:\Users\u\AppData\Roaming\agent-harbor\keys\hub.apikey",
        r"C:\Users\u\.local\state\agent-harbor\llm-proxy\k\device-token.json",
        // Outside every root: hidden by the shared entry list.
        r"C:\Users\u\.config\agent-harbor\credentials\vault",
        r"C:\Users\u\.config\agent-harbor\keys",
    ] {
        assert!(covered(&plan, path), "{path} is reachable: {plan:?}");
    }
    assert!(plan.kept_entry_by_entry.is_empty(), "{plan:?}");
}

/// The plan carries the shared entry set as it is: a path added to it for
/// every platform reaches the Windows sandbox without a Windows change.
#[test]
fn the_shared_entry_set_is_hidden_as_is() {
    let env = windows_env(&[]);
    let lookup = |key: &str| env.get(key).cloned();
    let sensitive = agent_harbor_sensitive_paths(StatePlatform::Windows, &lookup);
    let plan = plan_for(&env, &[], None);
    for path in &sensitive {
        assert!(
            plan.hidden.iter().any(|h| same_path(h, path)),
            "{path:?} missing: {plan:?}"
        );
    }
}

/// The user configuration file inside a hidden root stays readable; nothing
/// else there does.
#[test]
fn the_configuration_file_in_a_hidden_root_is_read_only() {
    let plan = plan_for(&windows_env(&[]), &[], None);
    assert!(
        plan.read_only.iter().any(|f| same_path(
            f,
            Path::new(r"C:\Users\u\AppData\Roaming\agent-harbor\config.toml")
        )),
        "{plan:?}"
    );
    assert!(plan.read_write.is_empty(), "{plan:?}");
}

/// A session reaches only its own secret directory: the launch's grant is a
/// read-write carve-out, with a passage through `session-secrets\`, and no
/// other session's directory is.
///
/// Falsified by making every grant a carve-out whether or not it lies in a
/// hidden path, or by listing the whole `session-secrets\` directory: then
/// `other` is reachable or the grant set no longer matches.
#[test]
fn a_session_reaches_only_its_own_secret_directory() {
    let own = p(r"C:\Users\u\AppData\Roaming\agent-harbor\session-secrets\s1");
    let outside = p(r"D:\work\repo");
    let plan = plan_for(&windows_env(&[]), &[own.clone(), outside.clone()], None);
    assert_eq!(plan.read_write, vec![own.clone()]);
    assert!(covered(
        &plan,
        r"C:\Users\u\AppData\Roaming\agent-harbor\session-secrets\other"
    ));
    assert!(
        plan.passages.iter().any(|(dir, to)| same_path(
            dir,
            Path::new(r"C:\Users\u\AppData\Roaming\agent-harbor\session-secrets")
        ) && same_path(to, &own)),
        "{plan:?}"
    );
    // The hidden root itself is not a passage: the launcher leaves its own
    // attributes readable.
    assert!(
        !plan
            .passages
            .iter()
            .any(|(dir, _)| same_path(dir, Path::new(r"C:\Users\u\AppData\Roaming\agent-harbor"))),
        "{plan:?}"
    );
}

/// An agent's managed home under `AH_HOME` is carried into the hidden root,
/// and `$AH_HOME\config.toml` stays readable.
#[test]
fn an_agent_home_under_ah_home_is_carried() {
    let ah_home = r"E:\ah";
    let agent_home = p(r"E:\ah\agents\claude");
    let plan = plan_for(
        &windows_env(&[("AH_HOME", ah_home)]),
        std::slice::from_ref(&agent_home),
        Some(&agent_home),
    );
    assert!(
        plan.hidden_roots.iter().any(|r| same_path(r, Path::new(ah_home))),
        "{plan:?}"
    );
    assert_eq!(plan.read_write, vec![agent_home.clone()]);
    assert!(
        plan.read_only.iter().any(|f| same_path(f, Path::new(r"E:\ah\config.toml"))),
        "{plan:?}"
    );
    assert!(
        plan.passages.iter().any(|(dir, _)| same_path(dir, Path::new(r"E:\ah\agents"))),
        "{plan:?}"
    );
}

/// A root that is the user's home, or that the launch grants itself, keeps
/// the entry list instead of being hidden whole.
#[test]
fn a_root_that_would_take_the_home_keeps_the_entry_list() {
    let plan = plan_for(&windows_env(&[("AH_HOME", PROFILE)]), &[], None);
    assert!(
        plan.kept_entry_by_entry
            .iter()
            .any(|(root, why)| same_path(root, Path::new(PROFILE)) && why.contains("home")),
        "{plan:?}"
    );
    assert!(!plan.hidden_roots.iter().any(|r| same_path(r, Path::new(PROFILE))));
    // Its sensitive entries are still hidden.
    assert!(covered(&plan, r"C:\Users\u\daemon.sqlite"), "{plan:?}");

    let granted = p(r"C:\Users\u\AppData\Local\agent-harbor");
    let plan = plan_for(&windows_env(&[]), std::slice::from_ref(&granted), None);
    assert!(
        plan.kept_entry_by_entry.iter().any(|(root, _)| same_path(root, &granted)),
        "{plan:?}"
    );
}

#[test]
fn paths_compare_the_windows_way() {
    assert!(same_path(Path::new(r"C:\A\b"), Path::new("c:/a/B/")));
    assert!(strictly_inside(Path::new(r"C:\a\b\c"), Path::new(r"c:\A")));
    assert!(!strictly_inside(Path::new(r"C:\ab"), Path::new(r"C:\a")));
    assert!(!strictly_inside(Path::new(r"C:\a"), Path::new(r"C:\a")));
    assert_eq!(
        ancestors(Path::new(r"C:\a\b\c")),
        vec![p(r"C:\"), p(r"C:\a"), p(r"C:\a\b")]
    );
    assert!(whole_root_blocker(Path::new(r"C:\"), &[], None, None).is_some());
}
