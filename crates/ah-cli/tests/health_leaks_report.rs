// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah health` reports leaked Agent Harbor ZFS objects — with count, age, size
//! and remediation — from the leak GC's own selection, and never destroys
//! anything (`specs/Task-Resource-Management.md` § "Owner death and the leak
//! GC").
//!
//! The real `ah` binary runs against a stand-in `zfs` on `PATH` that answers
//! the two read-only inventory queries with a fixed host (one registered
//! session closure whose owner is dead, one old unattributed snapshot, one
//! foreign dataset) and fails anything else, so a destroy attempt would show
//! up as an error. The owner registry is a temporary directory
//! (`AH_ZFS_OWNER_REGISTRY_DIR`) holding a record whose owner is a process
//! this test started and reaped.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const AH: &str = env!("CARGO_BIN_EXE_ah");

fn log_file(test: &str) -> (PathBuf, std::fs::File) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/health_leaks_report");
    std::fs::create_dir_all(&dir).expect("log dir");
    let path = dir.join(format!("{test}-{}.log", std::process::id()));
    let file = std::fs::File::create(&path).expect("log");
    (path, file)
}

fn fail_with_log(log_path: &std::path::Path, message: &str) -> ! {
    panic!("{message}\nfull log: {}", log_path.display());
}

fn start_ticks(pid: u32) -> u64 {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("stat");
    let rest = &raw[raw.rfind(')').expect("comm") + 1..];
    rest.split_whitespace().nth(19).expect("starttime").parse().expect("number")
}

#[test]
fn ah_health_reports_leaked_zfs_objects_with_age_size_and_remediation() {
    let (log_path, mut log) = log_file("ah_health_reports_leaked_zfs_objects");
    let scratch = tempfile::tempdir().expect("scratch");
    let bin = scratch.path().join("bin");
    let home = scratch.path().join("home");
    let registry = scratch.path().join("registry");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&home).expect("home");

    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let created = now - 3 * 3600;
    let old = now - 5 * 86_400;
    let branch = "branch-healthtest";
    let snapshot = format!("tank/ws@ah_snapshot_{branch}");
    let clone = format!("tank/ws-ah_branch_{branch}");
    let stray = "tank/home@ah_snapshot_branch-stray";
    let mut props = String::new();
    for (name, branch, lifecycle) in [
        (snapshot.as_str(), branch, "ephemeral-workspace"),
        (clone.as_str(), branch, "ephemeral-workspace"),
        (stray, "branch-stray", "ephemeral-workspace"),
    ] {
        props.push_str(&format!(
            "{name}\tah:owner\tah-local\n{name}\tah:branch\t{branch}\n\
             {name}\tah:lease-id\tzfs-workspace:{branch}\n{name}\tah:lifecycle\t{lifecycle}\n"
        ));
    }
    let listing = format!(
        "tank\t1\t{old}\t-\ntank/ws\t1\t{old}\t-\n{snapshot}\t3221225472\t{created}\t-\n\
         {clone}\t1073741824\t{created}\t{snapshot}\n{stray}\t5368709120\t{old}\t-\n\
         tank/foreign@other\t9\t{old}\t-\n"
    );
    std::fs::write(scratch.path().join("props.tsv"), props).expect("props");
    std::fs::write(scratch.path().join("list.tsv"), listing).expect("list");
    let fake_zfs = bin.join("zfs");
    std::fs::write(
        &fake_zfs,
        format!(
            "#!/bin/sh\necho \"zfs $*\" >> '{dir}/calls'\ncase \"$1\" in\n  get) cat '{dir}/props.tsv' ;;\n  \
             list) cat '{dir}/list.tsv' ;;\n  *) echo \"stand-in zfs refuses: $*\" >&2; exit 1 ;;\nesac\n",
            dir = scratch.path().display()
        ),
    )
    .expect("fake zfs");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&fake_zfs, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    // A dead owner: started, identified, killed and reaped.
    let mut owner = Command::new("sleep").arg("60").spawn().expect("owner");
    let owner_pid = owner.id();
    let owner_start = start_ticks(owner_pid);
    owner.kill().expect("kill owner");
    owner.wait().expect("reap owner");
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .expect("boot id")
        .trim()
        .to_string();
    std::fs::create_dir(&registry).expect("registry");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    }
    // The PID and time namespaces the pid was read in (the `ah` this test
    // runs shares them): a record from another namespace never proves its
    // owner dead.
    let ns = |name: &str| {
        std::fs::read_link(format!("/proc/self/ns/{name}"))
            .map(|target| target.to_string_lossy().into_owned())
    };
    let namespaces = format!(
        "{} {}",
        ns("pid").expect("pid namespace"),
        ns("time").unwrap_or_else(|_| "time:-".to_string())
    );
    let record = serde_json::json!({
        "version": 1,
        "branch": branch,
        "objects": { "kind": "session-workspace", "clone": clone, "snapshot": snapshot },
        "owner": {
            "pid": owner_pid,
            "start_ticks": owner_start,
            "boot_id": boot_id,
            "namespaces": namespaces,
        },
        "recorded_at_epoch": created,
    });
    std::fs::write(registry.join(format!("{branch}.json")), record.to_string()).expect("record");

    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run = |json: bool| {
        let mut command = Command::new(AH);
        command
            .arg("health")
            .args([
                "--supported-agents",
                "none",
                "--check-agent-credentials",
                "skip",
                "--skip-browser-profiles",
                "--skip-fs",
            ])
            .env("PATH", &path)
            .env("HOME", &home)
            .env("AH_ZFS_OWNER_REGISTRY_DIR", &registry)
            .env("AH_DEPLOYMENT_ID", "ah-local")
            .env("RUST_LOG", "warn")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("AH_HOME");
        if json {
            command.arg("--json");
        }
        command.reliable_output().expect("run ah health")
    };

    let out = run(true);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let _ = writeln!(
        log,
        "status={}\nstdout:\n{stdout}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let fail = |message: &str| fail_with_log(&log_path, message);
    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|error| {
        fail_with_log(&log_path, &format!("ah health --json is not JSON: {error}"))
    });
    let zfs = &json["leaks"]["zfs"];
    let check = |ok: bool, what: &str| {
        if !ok {
            fail(&format!("{what}: leaks.zfs = {zfs}"));
        }
    };
    check(zfs["checked"] == true, "the inventory was read");
    check(
        zfs["session_workspaces"]["leaked"] == 2,
        "both closure members are leaked",
    );
    check(
        zfs["session_workspaces"]["reclaimable_now"] == 2,
        "both are past the dead-owner grace",
    );
    check(
        zfs["session_workspaces"]["used_bytes"] == 4u64 << 30,
        "their size is reported",
    );
    check(
        zfs["session_workspaces"]["oldest_age_secs"]
            .as_u64()
            .is_some_and(|age| age >= 3 * 3600),
        "their age is reported",
    );
    check(
        zfs["unregistered"]["leaked"] == 1,
        "the unattributed snapshot is reported",
    );
    check(zfs["unregistered"]["names"][0] == stray, "by name");
    check(
        zfs["remediation"].as_array().is_some_and(|lines| lines.len() >= 2),
        "with remediation",
    );
    check(
        json["leaks"]["sandboxes"]["checked"] == true,
        "sandboxes were scanned",
    );

    let out = run(false);
    let human = String::from_utf8_lossy(&out.stdout).into_owned();
    let _ = writeln!(log, "human:\n{human}");
    if !human.contains("Leaked resources:")
        || !human
            .contains("ZFS session workspaces with a dead owner: 2 (2 reclaimable now), 4.0 GiB")
        || !human.contains("ah gc zfs-snapshots")
    {
        fail("the human report lacks the leaked-resources section");
    }

    // Read-only: only the two inventory queries ever reached `zfs`.
    let calls = std::fs::read_to_string(scratch.path().join("calls")).unwrap_or_default();
    let _ = writeln!(log, "zfs calls:\n{calls}");
    if calls
        .lines()
        .any(|call| !(call.starts_with("zfs get ") || call.starts_with("zfs list ")))
    {
        fail("ah health ran a zfs command other than the read-only queries");
    }
    // And the registry record is still there.
    if !registry.join(format!("{branch}.json")).exists() {
        fail("ah health removed an owner record");
    }
}
