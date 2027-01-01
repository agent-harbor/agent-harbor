// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the shared selection flags and their reduction. Nothing is
//! mocked: the real resolver runs against an empty configuration (the
//! built-ins only) or a layer the test writes, and the environment is a map
//! the test passes, so the ambient environment cannot change a result.

use super::*;
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::sandbox::HostView;
use clap::Parser as _;
use std::collections::BTreeMap;

/// The launch path these tests admit for (`ah agent start`).
const AGENT_START: LinuxLocalLaunchPath = LinuxLocalLaunchPath::AgentStart;

#[derive(clap::Parser, Debug)]
struct Cli {
    #[command(flatten)]
    selection: SandboxSelectionArgs,
    #[command(flatten)]
    overrides: SandboxOverrideArgs,
    #[arg(trailing_var_arg = true)]
    rest: Vec<String>,
}

fn parse(args: &[&str]) -> Cli {
    Cli::try_parse_from(std::iter::once("t").chain(args.iter().copied())).expect("parses")
}

fn no_env(_: &str) -> Option<String> {
    None
}

fn resolve_with(
    args: &[&str],
    env: &BTreeMap<&str, &str>,
    config: &EffectiveConfig,
) -> Result<ResolvedSandbox, SandboxSelectionRefused> {
    let cli = parse(args);
    let env = |name: &str| env.get(name).map(|v| (*v).to_string());
    resolve_invocation(
        SandboxInvocation {
            selection: &cli.selection,
            overrides: &cli.overrides,
            extra: &[],
            extra_overrides: &[],
            default_profile: crate::sandbox_selection::DEFAULT_PROFILE,
        },
        config,
        &env,
    )
}

fn resolve(args: &[&str]) -> Result<ResolvedSandbox, SandboxSelectionRefused> {
    resolve_with(args, &BTreeMap::new(), &EffectiveConfig::default())
}

#[test]
fn no_selection_resolves_to_the_builtin_local_profile() {
    let resolved = resolve(&[]).expect("resolves");
    assert_eq!(resolved.spec.origin.profile.as_str(), "local");
    assert_eq!(resolved.kind(), SandboxKind::Local);
    assert!(resolved.inherited_from.is_none());
}

#[test]
fn bare_sandbox_names_nothing_and_does_not_swallow_a_positional() {
    let cli = parse(&["--sandbox", "fix the bug"]);
    assert_eq!(cli.selection.sandbox.as_deref(), Some(""));
    assert_eq!(cli.rest, vec!["fix the bug".to_string()]);
    let bare = resolve(&["--sandbox"]).expect("resolves");
    let none = resolve(&[]).expect("resolves");
    assert_eq!(bare.spec.digest(), none.spec.digest());
}

#[test]
fn each_selection_spelling_selects_the_same_profile() {
    let digests: Vec<_> = [
        vec!["--sandbox-profile", "vm"],
        vec!["--sandbox=vm"],
        vec!["--sandbox-type", "vm"],
    ]
    .iter()
    .map(|args| resolve(args).expect("resolves").spec.digest())
    .collect();
    assert!(digests.windows(2).all(|p| p[0] == p[1]), "{digests:?}");
    let disabled = [
        vec!["--no-sandbox"],
        vec!["--sandbox=none"],
        vec!["--sandbox-profile", "disabled"],
    ]
    .iter()
    .map(|args| resolve(args).expect("resolves"))
    .collect::<Vec<_>>();
    assert!(disabled.iter().all(|r| r.kind() == SandboxKind::Disabled));
    assert!(disabled.windows(2).all(|p| p[0].spec.digest() == p[1].spec.digest()));
}

#[test]
fn conflicting_selections_are_refused_and_agreeing_ones_are_not() {
    for args in [
        vec!["--sandbox-profile", "vm", "--no-sandbox"],
        vec!["--sandbox=local", "--sandbox-type", "vm"],
        vec!["--sandbox", "--no-sandbox"],
    ] {
        let refused = resolve(&args).expect_err("conflict");
        assert_eq!(refused.ids(), vec!["sandbox_keys_conflict"], "{args:?}");
    }
    // The same profile named twice is one selection.
    resolve(&["--sandbox-profile", "vm", "--sandbox-type", "vm"]).expect("agreeing flags");
}

#[test]
fn unknown_profile_lists_the_resolvable_names() {
    let refused = resolve(&["--sandbox-profile", "no-such"]).expect_err("unknown");
    assert_eq!(refused.ids(), vec!["sandbox_profile_unknown"]);
    let text = refused.to_string();
    for name in ["local", "disabled", "devcontainer", "vm", "default-tight"] {
        assert!(text.contains(name), "{text}");
    }
}

#[test]
fn environment_selects_below_the_flags_and_overrides_below_the_flags() {
    let env = BTreeMap::from([
        ("AH_SANDBOX_PROFILE", "vm"),
        ("AH_SANDBOX_LIMITS_PIDS_MAX", "91"),
        ("AH_SANDBOX_ALLOW_NETWORK", "yes"),
    ]);
    let config = EffectiveConfig::default();
    let from_env = resolve_with(&[], &env, &config).expect("resolves");
    assert_eq!(from_env.kind(), SandboxKind::Vm);
    assert_eq!(from_env.spec.limits.pids_max(), Some(91));
    assert_eq!(from_env.spec.network, NetworkPolicy::Host);
    let flags_win = resolve_with(
        &["--sandbox-profile", "local", "--pids-max", "92"],
        &env,
        &config,
    )
    .expect("resolves");
    assert_eq!(flags_win.kind(), SandboxKind::Local);
    assert_eq!(flags_win.spec.limits.pids_max(), Some(92));
    // A value the variable cannot carry is refused naming the variable.
    let bad = BTreeMap::from([("AH_SANDBOX_DEBUG", "perhaps")]);
    let refused = resolve_with(&[], &bad, &config).expect_err("invalid");
    assert!(
        refused.to_string().contains("AH_SANDBOX_DEBUG"),
        "{refused}"
    );
}

#[test]
fn every_override_flag_reaches_the_spec() {
    let resolved = resolve(&[
        "--mode",
        "static",
        "--allow-network",
        "yes",
        "--allow-containers",
        "no",
        "--allow-vms",
        "no",
        "--allow-kvm",
        "no",
        "--debug",
        "no",
        "--no-escape",
        "--mmap-exec-policy",
        "deny-with-allowlist",
        "--mmap-exec-allow",
        "/usr/bin/x",
        "--mount-rw",
        "/rw",
        "--overlay",
        "/ov",
        "--blacklist",
        "/hidden",
        "--tmpfs-size",
        "64m",
        "--pids-max",
        "33",
        "--memory-max",
        "1G",
        "--memory-high",
        "512m",
        "--cpu-max",
        "200000 100000",
    ])
    .expect("resolves");
    let spec = &resolved.spec;
    assert_eq!(spec.filesystem.access, FsAccessMode::Static);
    assert_eq!(spec.network, NetworkPolicy::Host);
    assert!(!spec.nesting.containers && !spec.nesting.vms && !spec.nesting.kvm);
    assert!(!spec.process.debug);
    assert_eq!(spec.escape, EscapePolicy::Denied);
    assert_eq!(
        spec.process.mmap_exec.policy,
        ah_domain_types::sandbox::MmapExecPolicy::DenyWithAllowlist
    );
    assert_eq!(spec.process.mmap_exec.allowlist[0].as_str(), "/usr/bin/x");
    assert_eq!(spec.filesystem.rw_paths[0].as_str(), "/rw");
    assert_eq!(spec.filesystem.overlay_paths[0].as_str(), "/ov");
    assert!(spec.filesystem.hidden_paths.iter().any(|p| p.as_str() == "/hidden"));
    assert_eq!(spec.filesystem.tmpfs_size.bytes(), 64 * 1024 * 1024);
    assert_eq!(spec.limits.pids_max(), Some(33));
    assert_eq!(spec.limits.memory_max().map(|s| s.bytes()), Some(1 << 30));
    assert_eq!(
        spec.limits.memory_high().map(|s| s.bytes()),
        Some(512 << 20)
    );
    assert_eq!(
        spec.limits.cpu_max().map(|c| (c.quota_us(), c.period_us())),
        Some((200_000, 100_000))
    );
    // The CLI round trip a parent uses for a child is lossless.
    let cli = parse(&[
        "--pids-max",
        "33",
        "--allow-network",
        "yes",
        "--mount-rw",
        "/rw",
    ]);
    let again = parse(&cli.overrides.to_cli_args().iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(again.overrides, cli.overrides);
}

/// The paths a user names are those of the command line, as long as no program
/// says that it filled the command line from a configuration. That mark
/// survives the round trip to a child.
#[test]
fn configured_paths_are_not_the_users() {
    let named = ["--mount-rw", "/rw", "--overlay", "/ov"];
    let cli = parse(&named);
    assert_eq!(
        cli.overrides.paths_named_by_the_user(),
        ["/rw", "/ov"].map(std::path::PathBuf::from)
    );
    let cli = parse(&[&named[..], &["--configured-paths"]].concat());
    let again = parse(&cli.overrides.to_cli_args().iter().map(String::as_str).collect::<Vec<_>>());
    for cli in [cli, again] {
        assert!(cli.overrides.paths_named_by_the_user().is_empty());
    }
}

/// Exposing `/dev/kvm` implies VM workloads in the lowered `[sandbox]`
/// settings, whatever `--allow-vms` says, as the `[sandbox]` validation
/// (`allow-kvm` requires `vm`) expects. Checked on the lowering itself,
/// since Linux `local` admission refuses `--allow-vms no` before it lowers
/// (SBP-M4). Control: without `--allow-kvm yes`, `--allow-vms no` lowers to
/// `vm` off, so the `vm` on is the implication.
#[test]
fn kvm_implies_vms_in_the_lowered_settings() {
    let resolved = resolve(&["--allow-vms", "no", "--allow-kvm", "yes"]).expect("resolves");
    assert!(!resolved.spec.nesting.vms && resolved.spec.nesting.kvm);
    let settings = sandbox_settings(&resolved.spec, &sensitive_data_paths());
    assert_eq!(
        settings.vm,
        Some(true),
        "--allow-kvm yes implies VM workloads"
    );
    assert_eq!(settings.allow_kvm, Some(true));
    settings.validate().expect("kvm with implied vm validates");
    let resolved = resolve(&["--allow-vms", "no"]).expect("resolves");
    let settings = sandbox_settings(&resolved.spec, &sensitive_data_paths());
    assert_eq!(settings.vm, Some(false), "control: --allow-vms no alone");
}

#[test]
fn a_tighten_only_profile_refuses_a_widening_flag_naming_it() {
    let refused = resolve(&[
        "--sandbox-profile",
        "default-tight",
        "--allow-network",
        "yes",
    ])
    .expect_err("widens");
    assert_eq!(refused.ids(), vec!["sandbox_override_widens_profile"]);
    assert!(refused.to_string().contains("--allow-network"), "{refused}");
}

#[test]
fn configured_limits_reach_the_spec() {
    let config = EffectiveConfig::new(vec![ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::InvokingUser),
        origin: Some("/home/u/.config/agent-harbor/config.toml".into()),
        document: serde_json::json!({"sandbox": {"limits": {"pids-max": 77, "memory-max": "333M"}}}),
    }]);
    let resolved = resolve_with(&[], &BTreeMap::new(), &config).expect("resolves");
    assert_eq!(resolved.spec.limits.pids_max(), Some(77));
    assert_eq!(
        resolved.spec.limits.memory_max().map(|s| s.bytes()),
        Some(333 * 1024 * 1024)
    );
    let lowered = lower_to_sandbox_config(&resolved.spec, &sensitive_data_paths(), AGENT_START)
        .expect("lowers");
    let limits = lowered.limits.expect("limits");
    assert_eq!(limits.pids_max, Some(77));
    assert_eq!(limits.memory_max.as_deref(), Some("349175808"));
}

#[test]
fn a_handed_over_spec_is_read_not_resolved_and_conflicts_with_flags() {
    let dir = tempfile::tempdir().expect("tempdir");
    let parent = resolve(&["--pids-max", "55"]).expect("resolves");
    let path = write_spec_file(&parent.spec, dir.path()).expect("writes");
    let path_text = path.to_string_lossy().into_owned();
    // The environment would select another profile; it is not consulted.
    let env = BTreeMap::from([("AH_SANDBOX_PROFILE", "vm")]);
    let child = resolve_with(
        &["--resolved-sandbox-spec", &path_text],
        &env,
        &EffectiveConfig::default(),
    )
    .expect("reads");
    assert_eq!(child.spec.digest(), parent.spec.digest());
    assert_eq!(child.inherited_from.as_deref(), Some(path.as_path()));
    let refused =
        resolve(&["--resolved-sandbox-spec", &path_text, "--no-sandbox"]).expect_err("two");
    assert_eq!(refused.ids(), vec!["sandbox_keys_conflict"]);
    std::fs::write(&path, "{\"schema_version\": 1}").expect("corrupt");
    let refused = resolve(&["--resolved-sandbox-spec", &path_text]).expect_err("invalid");
    assert_eq!(refused.ids(), vec!["sandbox_value_invalid"]);
}

fn profile_config(profile: serde_json::Value) -> EffectiveConfig {
    EffectiveConfig::new(vec![ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::InvokingUser),
        origin: None,
        document: serde_json::json!({"sandbox-profiles": {"p": profile}}),
    }])
}

/// The fields Linux `local` admits since SBP-M4 (an egress allowlist,
/// brokered egress, a restricted host view) lower, with the Linux lowering
/// carrying them; io.max is still refused, naming its field.
#[cfg(target_os = "linux")]
#[test]
fn linux_local_admits_its_measured_fields_and_refuses_io_max() {
    for profile in [
        serde_json::json!({"network": "allowlist", "egress-allowlist": ["example.com"]}),
        serde_json::json!({"network": "brokered"}),
        serde_json::json!({"host-view": "system"}),
        serde_json::json!({"host-view": "none"}),
    ] {
        let resolved = resolve_with(
            &["--sandbox-profile", "p"],
            &BTreeMap::new(),
            &profile_config(profile.clone()),
        )
        .expect("resolves");
        let admitted =
            admit_sandbox(&resolved.spec, &sensitive_data_paths(), AGENT_START).expect("admitted");
        assert_eq!(
            admitted.settings.allow_network,
            Some(false),
            "{profile}: restricted"
        );
        assert!(
            admitted.linux_local.is_some(),
            "{profile}: the Linux lowering"
        );
    }
    let resolved = resolve_with(
        &["--sandbox-profile", "p"],
        &BTreeMap::new(),
        &profile_config(serde_json::json!({"limits": {"io-max": "8:0 rbps=1000"}})),
    )
    .expect("resolves");
    let refused = admit_sandbox(&resolved.spec, &sensitive_data_paths(), AGENT_START)
        .expect_err("io.max is refused");
    assert_eq!(refused.ids(), vec![NOT_ENFORCED_ID]);
    assert!(refused.to_string().contains("limits.io_max"), "{refused}");
    // The negative control: an unrestricted network lowers to an open uplink.
    let resolved = resolve_with(
        &["--sandbox-profile", "p"],
        &BTreeMap::new(),
        &profile_config(serde_json::json!({"network": "host"})),
    )
    .expect("resolves");
    let lowered = lower_to_sandbox_config(&resolved.spec, &sensitive_data_paths(), AGENT_START)
        .expect("lowers");
    assert_eq!(lowered.allow_network, Some(true));
}

/// `tmpfs-size` defaults relative to the spec's own `memory-max`, so a
/// launch that sets only `--memory-max` has not set it and its default is
/// half that limit; an explicit `--tmpfs-size` is admitted on both launch
/// paths, which both size their private `/tmp` from it (SBP-M4), and lowered
/// as given.
#[cfg(target_os = "linux")]
#[test]
fn tmpfs_size_is_admitted_on_both_launch_paths_and_lowered() {
    for path in [AGENT_START, LinuxLocalLaunchPath::Sandbox] {
        let memory_only = resolve(&["--memory-max", "1G"]).expect("resolves");
        let admitted = admit_sandbox(&memory_only.spec, &sensitive_data_paths(), path)
            .expect("an unset tmpfs-size is its default");
        assert_eq!(
            admitted.settings.tmpfs_size.as_deref(),
            Some("536870912"),
            "{path:?}: half of --memory-max 1G"
        );
        let sized = resolve(&["--tmpfs-size", "64m"]).expect("resolves");
        let admitted = admit_sandbox(&sized.spec, &sensitive_data_paths(), path)
            .unwrap_or_else(|refused| panic!("{path:?} applies --tmpfs-size: {refused}"));
        assert_eq!(
            admitted.settings.tmpfs_size.as_deref(),
            Some("67108864"),
            "{path:?}: --tmpfs-size 64m"
        );
    }
}

/// `--allow-containers no` is admitted on both launch paths, which both
/// deny the workload namespace creation under it (SBP-M4), and lowered as
/// `containers = false`, which each path hands to `create_sandbox`; `yes`
/// lowers as `true`.
#[cfg(target_os = "linux")]
#[test]
fn containers_is_admitted_on_both_launch_paths_and_lowered() {
    for path in [AGENT_START, LinuxLocalLaunchPath::Sandbox] {
        for (value, lowered) in [("no", false), ("yes", true)] {
            let resolved = resolve(&["--allow-containers", value]).expect("resolves");
            let admitted = admit_sandbox(&resolved.spec, &sensitive_data_paths(), path)
                .unwrap_or_else(|refused| {
                    panic!("{path:?} enforces --allow-containers {value}: {refused}")
                });
            assert_eq!(
                admitted.settings.containers,
                Some(lowered),
                "{path:?}: --allow-containers {value}"
            );
        }
    }
}

/// A devcontainer spec with an egress allowlist is refused naming `network`
/// (no test has measured that cell), and the same spec without it is
/// admitted; a pids limit other than the kind's default is refused too.
#[cfg(target_os = "linux")]
#[test]
fn a_devcontainer_refuses_each_unmeasured_field() {
    for (profile, field) in [
        (
            serde_json::json!({"kind": "devcontainer", "network": "allowlist", "egress-allowlist": ["example.com"]}),
            "network",
        ),
        (
            serde_json::json!({"kind": "devcontainer", "limits": {"pids-max": 77}}),
            "limits.pids_max",
        ),
        (
            serde_json::json!({"kind": "vm", "host-view": "system"}),
            "filesystem.host_view",
        ),
    ] {
        let resolved = resolve_with(
            &["--sandbox-profile", "p"],
            &BTreeMap::new(),
            &profile_config(profile.clone()),
        )
        .expect("resolves");
        let refused = admit_sandbox(&resolved.spec, &sensitive_data_paths(), AGENT_START)
            .expect_err("an unmeasured field is refused");
        assert_eq!(refused.ids(), vec![NOT_ENFORCED_ID], "{profile}");
        assert!(refused.to_string().contains(field), "{profile}: {refused}");
    }
    let resolved = resolve_with(
        &["--sandbox-profile", "p"],
        &BTreeMap::new(),
        &profile_config(serde_json::json!({"kind": "devcontainer"})),
    )
    .expect("resolves");
    let admitted =
        admit_sandbox(&resolved.spec, &sensitive_data_paths(), AGENT_START).expect("admitted");
    assert!(
        admitted.linux_local.is_none(),
        "a guest has no local lowering"
    );
}

/// macOS and Windows have no admission yet: their launch paths refuse every
/// field they do not enforce.
#[cfg(not(target_os = "linux"))]
#[test]
fn lowering_refuses_each_field_no_launch_path_enforces() {
    for (profile, field) in [
        (
            serde_json::json!({"network": "allowlist", "egress-allowlist": ["example.com"]}),
            "network",
        ),
        (serde_json::json!({"network": "brokered"}), "network"),
        (
            serde_json::json!({"host-view": "system"}),
            "filesystem.host_view",
        ),
        (
            serde_json::json!({"limits": {"io-max": "8:0 rbps=1000"}}),
            "limits.io_max",
        ),
    ] {
        let resolved = resolve_with(
            &["--sandbox-profile", "p"],
            &BTreeMap::new(),
            &profile_config(profile.clone()),
        )
        .expect("resolves");
        let refused = lower_to_sandbox_config(&resolved.spec, &sensitive_data_paths(), AGENT_START)
            .expect_err("not enforced");
        assert_eq!(refused.ids(), vec![NOT_ENFORCED_ID], "{profile}");
        assert!(refused.to_string().contains(field), "{refused}");
    }
    // The negative control: the same profile without those fields lowers.
    let resolved = resolve_with(
        &["--sandbox-profile", "p"],
        &BTreeMap::new(),
        &profile_config(serde_json::json!({"network": "host"})),
    )
    .expect("resolves");
    let lowered = lower_to_sandbox_config(&resolved.spec, &sensitive_data_paths(), AGENT_START)
        .expect("lowers");
    assert_eq!(lowered.allow_network, Some(true));
}

#[test]
fn the_sensitive_state_is_not_handed_over_as_a_user_blacklist() {
    let resolved = resolve(&["--blacklist", "/mine"]).expect("resolves");
    let sensitive = sensitive_data_paths();
    assert!(
        !sensitive.is_empty(),
        "vacuity: the host has an Agent Harbor state set"
    );
    let lowered = lower_to_sandbox_config(&resolved.spec, &sensitive, AGENT_START).expect("lowers");
    assert_eq!(lowered.blacklist_paths, vec!["/mine".to_string()]);
}

/// The refusal of `resolved` on `path`, as its launch asks for it.
#[cfg(target_os = "linux")]
fn path_list_refusal(resolved: &ResolvedSandbox, path: LinuxLocalLaunchPath) -> Option<String> {
    match refuse_unapplied_path_lists(resolved, path) {
        Ok(()) => None,
        Err(refused) => {
            assert_eq!(refused.ids(), ["sandbox_keys_conflict"], "{refused}");
            Some(refused.to_string())
        }
    }
}

/// A hidden or an overlaid place is refused in the dynamic mode, the default,
/// on both launch paths and whichever source named it: a flag, a person's
/// file, a repository's (which may add a hidden place, so only that list is
/// given there), the selected profile. The refusal names the
/// setting, the entry and the mode that applies it. The same settings in the
/// static mode, and an empty list, are admitted.
#[cfg(target_os = "linux")]
#[test]
fn a_path_list_is_refused_in_the_dynamic_mode_whatever_named_it() {
    let layer = |tag: &str, tier, document| {
        EffectiveConfig::new(vec![ConfigLayerView {
            scope: ScopeRef::new(tag, tier),
            origin: None,
            document,
        }])
    };
    for (key, flag) in [
        ("blacklist-paths", "--blacklist"),
        ("overlay-paths", "--overlay"),
    ] {
        let sources = |mode: &str, entries: serde_json::Value| {
            let section = serde_json::json!({"sandbox": {"mode": mode, key: entries}});
            let profile = serde_json::json!({
                "sandbox": {"profile": "mine"},
                "sandbox-profiles": {"mine": {"extends": "local", "mode": mode, key: entries}},
            });
            let mut sources = vec![
                ("user", ConfigScopeTier::Configured, section),
                ("profile", ConfigScopeTier::Configured, profile),
            ];
            if key == "blacklist-paths" && mode == "dynamic" {
                let added = serde_json::json!({"sandbox": {key: entries}});
                sources.push(("repo", ConfigScopeTier::Untrusted, added));
            }
            sources
        };
        for path in [AGENT_START, LinuxLocalLaunchPath::Sandbox] {
            let by_flag = |mode: &[&str]| {
                let args = [mode, &[flag, "/srv/place"]].concat();
                path_list_refusal(&resolve(&args).expect("resolves"), path)
            };
            let why = by_flag(&[]).unwrap_or_else(|| panic!("{flag} on {path:?} was admitted"));
            for part in [
                format!("sandbox.{key} names \"/srv/place\""),
                "--sandbox-mode static".to_string(),
            ] {
                assert!(why.contains(&part), "{part:?} missing: {why}");
            }
            assert_eq!(by_flag(&["--mode", "static"]), None, "{flag} on {path:?}");

            for (mode, entries, refused) in [
                ("dynamic", serde_json::json!(["/srv/place"]), true),
                ("dynamic", serde_json::json!([]), false),
                ("static", serde_json::json!(["/srv/place"]), false),
            ] {
                for (source, tier, document) in sources(mode, entries.clone()) {
                    let what = format!("{key} = {entries} from {source}, {mode}, {path:?}");
                    let resolved =
                        resolve_with(&[], &BTreeMap::new(), &layer(source, tier, document))
                            .unwrap_or_else(|error| panic!("{what}: {error}"));
                    let why = path_list_refusal(&resolved, path);
                    assert_eq!(why.is_some(), refused, "{what}: {why:?}");
                    assert!(
                        why.is_none_or(|why| why.contains("/srv/place")),
                        "{what}: the entry is named"
                    );
                }
            }
        }
    }
}

/// A launch with nothing configured is not refused for Agent Harbor's own
/// state, which every spec hides, wherever this process would look for that
/// state later; neither is a launch without a sandbox, nor a handed-over spec,
/// whose hidden places the command that wrote it has judged. An overlay in a
/// handed-over spec is judged.
#[test]
fn the_state_every_spec_hides_is_no_refusal() {
    let refusal = |resolved: &ResolvedSandbox| refuse_unapplied_path_lists(resolved, AGENT_START);
    let state = PathBuf::from("/srv/moved-state/daemon.sqlite");
    let mut resolved = resolve(&[]).expect("resolves");
    assert!(
        !resolved.own_state.is_empty() && !resolved.spec.filesystem.hidden_paths.is_empty(),
        "vacuity: the spec hides that state"
    );
    assert_eq!(refusal(&resolved), Ok(()));

    // State that lies where a later look, in another environment, would not
    // find it.
    resolved.spec.filesystem.hidden_paths =
        resolve(&["--blacklist", "/srv/moved-state/daemon.sqlite"])
            .expect("resolves")
            .spec
            .filesystem
            .hidden_paths;
    resolved.own_state.push(state);
    assert_eq!(refusal(&resolved), Ok(()));
    assert_eq!(
        refusal(&resolve(&["--no-sandbox"]).expect("resolves")),
        Ok(())
    );

    for (flag, judged) in [("--blacklist", false), ("--overlay", true)] {
        let mut handed = resolve(&[flag, "/srv/place"]).expect("resolves");
        handed.inherited_from = Some("/srv/spec.json".into());
        assert_eq!(refusal(&handed).is_err(), judged, "{flag}");
    }
}

#[test]
fn selection_cli_args_round_trip() {
    for args in [
        vec!["--sandbox-profile", "vm"],
        vec!["--sandbox"],
        vec!["--sandbox=x"],
        vec!["--no-sandbox"],
    ] {
        let cli = parse(&args);
        let again =
            parse(&cli.selection.to_cli_args().iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(again.selection, cli.selection, "{args:?}");
    }
    let _ = no_env("x");
}

/// A third-party grant session resolves `third_party_native_minimal_v1`
/// (the policy floor pins it), and no launch path routes that profile through
/// the grant router yet (SBP-M10), so admission refuses it rather than run
/// the session in a generic sandbox: with the brokered network and the empty
/// host view taken away, the confinement itself still refuses, so no path
/// lowers a confinement spec without the router's witness.
#[test]
fn a_third_party_confinement_spec_is_never_lowered() {
    // This release refuses a command that names the profile before it
    // resolves (`ah_config_types::third_party_launch`), so the spec below is
    // the built-in's, resolved by the profile resolver itself.
    let profile = ah_config_types::policy_floor::THIRD_PARTY_SANDBOX_PROFILE;
    let named = resolve(&["--sandbox-profile", profile]).expect_err("the name is refused");
    assert_eq!(
        named.ids(),
        vec![ah_config_types::third_party_launch::REFUSED_ID]
    );
    let config = EffectiveConfig::default();
    let spec = resolve_sandbox_spec(
        &SandboxRequest {
            profile: Some(FlagValue {
                value: profile.to_string(),
                flag: "--sandbox-profile".to_string(),
            }),
            default_profile: DEFAULT_PROFILE.to_string(),
            ..SandboxRequest::default()
        },
        &config,
        &SandboxProfileCatalog::from_config(&config),
    )
    .expect("the built-in resolves");
    assert!(
        spec.confinement.is_some(),
        "the built-in carries its confinement"
    );
    let refused = lower_to_sandbox_config(&spec, &sensitive_data_paths(), AGENT_START)
        .expect_err("a confinement spec is not lowered");
    assert_eq!(refused.ids(), vec![NOT_ENFORCED_ID]);

    let mut only_confinement = spec.clone();
    only_confinement.network = NetworkPolicy::None;
    only_confinement.filesystem.host_view = HostView::Full;
    // The profile also turns the nesting and `process` switches off, which
    // Linux `local` refuses as not enforced yet (SBP-M4); the `local`
    // defaults leave the confinement the only field to refuse.
    let local = resolve(&[]).expect("local").spec;
    only_confinement.nesting = local.nesting;
    only_confinement.process = local.process.clone();
    let refused = lower_to_sandbox_config(&only_confinement, &sensitive_data_paths(), AGENT_START)
        .expect_err("the confinement alone is refused");
    assert_eq!(refused.ids(), vec![NOT_ENFORCED_ID]);
    assert!(refused.to_string().contains("confinement"), "{refused}");

    // Negative control: the same spec without the confinement lowers.
    only_confinement.confinement = None;
    lower_to_sandbox_config(&only_confinement, &sensitive_data_paths(), AGENT_START)
        .expect("without the confinement it lowers");
}
