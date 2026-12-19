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
            third_party_stores: &[],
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
/// list (audit SEC-699: voice captures, database backups, the LLM proxy's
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
/// read-write carve-out, and no other session's directory is. (The directory
/// is `session-secrets\<id>` in a state root, where the launch hands one.)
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

/// Every directory above a hidden path, up to the user's profile, is guarded
/// against moving or deleting what is below it; nothing above the profile,
/// and nothing already hidden, is.
///
/// Falsified by stopping at the parent: `AppData` and the profile then lack
/// the guard, and renaming `Roaming` would move a hidden root away.
#[test]
fn the_directories_above_a_hidden_path_are_guarded_up_to_the_profile() {
    let plan = plan_for(&windows_env(&[]), &[], None);
    let guarded = |path: &str| plan.guarded_ancestors.iter().any(|g| same_path(g, Path::new(path)));
    for dir in [
        r"C:\Users\u\AppData\Roaming",
        r"C:\Users\u\AppData\Local",
        r"C:\Users\u\AppData",
        r"C:\Users\u",
        r"C:\Users\u\.config\agent-harbor\credentials",
        r"C:\Users\u\.local\state",
    ] {
        assert!(guarded(dir), "{dir} is not guarded: {plan:?}");
    }
    assert!(!guarded(r"C:\Users"), "{plan:?}");
    assert!(!guarded(r"C:\"), "{plan:?}");
    // Below a hidden root nothing needs a guard of its own.
    assert!(
        !plan
            .guarded_ancestors
            .iter()
            .any(|g| strictly_inside(g, Path::new(r"C:\Users\u\AppData\Roaming\agent-harbor"))),
        "{plan:?}"
    );
    // A hidden path outside the profile guards only its parent.
    let plan = plan_for(&windows_env(&[("AH_HOME", r"E:\data\ah")]), &[], None);
    assert!(
        plan.guarded_ancestors.iter().any(|g| same_path(g, Path::new(r"E:\data"))),
        "{plan:?}"
    );
    assert!(
        !plan.guarded_ancestors.iter().any(|g| same_path(g, Path::new(r"E:\"))),
        "{plan:?}"
    );
}

/// Agent Harbor's own entry directories outside the hidden roots are created
/// before the hiding, so a workload cannot create one first; those inside a
/// hidden root are not (the root covers them).
#[test]
fn own_entry_directories_outside_the_roots_are_created() {
    let plan = plan_for(&windows_env(&[]), &[], None);
    let creates = |path: &str| plan.dirs_to_create.iter().any(|d| same_path(d, Path::new(path)));
    for dir in [
        r"C:\Users\u\.config\agent-harbor\credentials\vault",
        r"C:\Users\u\.config\agent-harbor\credentials\keys",
        r"C:\Users\u\.config\agent-harbor\credentials\temp",
        r"C:\Users\u\.config\agent-harbor\keys",
    ] {
        assert!(creates(dir), "{dir} is not created: {plan:?}");
    }
    assert!(
        !plan
            .dirs_to_create
            .iter()
            .any(|d| strictly_inside(d, Path::new(r"C:\Users\u\AppData\Roaming\agent-harbor"))),
        "{plan:?}"
    );
}

/// The other programs' stores are marked so the launcher can treat a
/// permission it cannot change there as a warning.
#[test]
fn third_party_stores_are_marked() {
    let env = windows_env(&[]);
    let lookup = |key: &str| env.get(key).cloned();
    let store = p(r"C:\Users\u\AppData\Roaming\Thunderbird");
    let plan = windows_hide_plan(
        &lookup,
        WindowsHideLaunch {
            sensitive_paths: std::slice::from_ref(&store),
            third_party_stores: std::slice::from_ref(&store),
            read_write_grants: &[],
            workload_home: None,
        },
    );
    assert!(plan.is_third_party(&store), "{plan:?}");
    assert!(!plan.is_third_party(Path::new(r"C:\Users\u\AppData\Roaming\agent-harbor")));
}

#[test]
fn verbatim_and_unc_paths_compare_the_windows_way() {
    assert!(same_path(
        Path::new(r"\\?\C:\Users\u"),
        Path::new(r"c:\users\U\")
    ));
    assert!(same_path(
        Path::new(r"\\?\UNC\server\share\d"),
        Path::new(r"\\server\share\d")
    ));
    assert!(strictly_inside(
        Path::new(r"\\?\C:\a\.\b"),
        Path::new(r"C:\a")
    ));
    assert!(whole_root_blocker(Path::new(r"\\server\share"), &[], None, None).is_some());
    assert!(whole_root_blocker(Path::new(r"\\server\share\ah"), &[], None, None).is_none());
}

/// Only Agent Harbor's own directories above a hidden entry refuse new
/// entries; the user's home never does, even when it holds Agent Harbor's
/// state (an `AH_HOME` set to the profile).
///
/// Falsified by guarding every parent against creation: the profile then
/// refuses new files for every sandbox, durably.
#[test]
fn only_agent_harbor_directories_refuse_new_entries() {
    let plan = plan_for(&windows_env(&[]), &[], None);
    let refuses = |path: &str| plan.create_guarded.iter().any(|g| same_path(g, Path::new(path)));
    assert!(refuses(r"C:\Users\u\.config\agent-harbor"), "{plan:?}");
    assert!(
        refuses(r"C:\Users\u\.config\agent-harbor\credentials"),
        "{plan:?}"
    );
    assert!(!refuses(r"C:\Users\u"), "{plan:?}");
    assert!(!refuses(r"C:\Users\u\AppData\Roaming"), "{plan:?}");
    assert!(!refuses(r"C:\Users\u\.local\state"), "{plan:?}");

    let plan = plan_for(&windows_env(&[("AH_HOME", PROFILE)]), &[], None);
    assert!(
        plan.guarded_ancestors.iter().any(|g| same_path(g, Path::new(PROFILE))),
        "{plan:?}"
    );
    assert!(
        !plan.create_guarded.iter().any(|g| same_path(g, Path::new(PROFILE))),
        "{plan:?}"
    );
}

/// The overrides name places outside the state roots. The recordings
/// directory is created and hidden, and the directory of an override file is
/// listed in `override_dirs` (created and made to refuse new entries when
/// missing), so the workload cannot create either first.
///
/// Falsified by dropping the overrides loop of `windows_hide_plan`: the
/// recordings directory is then neither created nor hidden, and the
/// database's and key's directories are not listed.
#[test]
fn override_places_are_created_and_refuse_new_entries() {
    let env = windows_env(&[
        ("AH_DAEMON_DB_PATH", r"D:\ah\db\daemon.sqlite"),
        ("AH_CHAT_HISTORY_KEY_FILE", r"D:\ah\keys\history.key"),
        ("AH_RECORDINGS_DIR", r"D:\ah\rec"),
    ]);
    let plan = plan_for(&env, &[], None);
    let has = |list: &[PathBuf], path: &str| list.iter().any(|d| same_path(d, Path::new(path)));
    assert!(has(&plan.dirs_to_create, r"D:\ah\rec"), "{plan:?}");
    assert!(covered(&plan, r"D:\ah\rec\s1\rec.ahr"), "{plan:?}");
    for dir in [r"D:\ah\db", r"D:\ah\keys"] {
        assert!(has(&plan.override_dirs, dir), "{dir} not listed: {plan:?}");
        // Never create-guarded by the plan itself: the launcher guards only
        // a directory it creates.
        assert!(!has(&plan.create_guarded, dir), "{dir} guarded: {plan:?}");
    }
    assert!(plan.unguarded_overrides.is_empty(), "{plan:?}");
}

/// An override directory the workload must be able to write is never listed
/// for guarding: the entry is named in `unguarded_overrides` instead. That
/// covers the workload's home, a directory holding a read-write grant, and a
/// directory holding the user's home.
#[test]
fn an_override_in_a_directory_the_workload_writes_is_reported_not_guarded() {
    for (key, value, grants, workload_home) in [
        (
            "AH_CHAT_HISTORY_KEY_FILE",
            r"D:\agent-home\history.key",
            vec![],
            Some(r"D:\agent-home"),
        ),
        (
            "AH_DAEMON_DB_PATH",
            r"C:\src\daemon.sqlite",
            vec![p(r"C:\src\proj")],
            None,
        ),
        (
            "AH_CHAT_HISTORY_KEY_FILE",
            r"C:\Users\history.key",
            vec![],
            None,
        ),
    ] {
        let env = windows_env(&[(key, value)]);
        let plan = plan_for(&env, &grants, workload_home.map(Path::new));
        assert!(plan.override_dirs.is_empty(), "{value}: {plan:?}");
        assert!(
            plan.unguarded_overrides
                .iter()
                .any(|(entry, _)| same_path(entry, Path::new(value))),
            "{value}: {plan:?}"
        );
    }
}

/// The override-place record lives in a state root hidden whole, and never
/// in one holding a read-write carve-out, so no workload can reach it.
///
/// Falsified by taking the first hidden root regardless of the carve-outs
/// (the record then lands in the root a grant opens to the workload).
#[test]
fn the_place_record_is_kept_where_no_workload_reaches() {
    let plan = plan_for(&windows_env(&[]), &[], None);
    let record = plan.place_record.as_deref().expect("a record place");
    assert!(
        plan.hidden_roots.iter().any(|r| strictly_inside(record, r)),
        "{record:?} is not in a hidden root: {plan:?}"
    );
    let first = plan.hidden_roots[0].clone();
    let grant = first.join("artifacts");
    let granted = plan_for(&windows_env(&[]), std::slice::from_ref(&grant), None);
    if let Some(record) = granted.place_record.as_deref() {
        assert!(
            !granted.read_write.iter().any(|w| {
                record
                    .parent()
                    .is_some_and(|root| same_path(w, root) || strictly_inside(w, root))
            }),
            "{record:?} is in a root holding a carve-out: {granted:?}"
        );
        assert!(
            granted.hidden_roots.iter().any(|r| strictly_inside(record, r)),
            "{record:?} is not in a hidden root: {granted:?}"
        );
    }
}
