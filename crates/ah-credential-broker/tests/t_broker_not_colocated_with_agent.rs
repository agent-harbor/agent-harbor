// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M18** named verification test `t_broker_not_colocated_with_agent`:
//!
//! > the third-party agent child and the broker do not share a UID, and
//! > `/proc/$PPID/{mem,environ}` yields no credential
//!
//! # This is the first TPWI test whose subject is the OS, not a type
//!
//! Everything else in this campaign can be settled by a function's return value. This
//! cannot: `ptrace_may_access` and the `/proc` permission checks are kernel decisions,
//! and the only input the kernel takes for all of them is which UID each process runs
//! as. A mocked UID here would let the walk pass while proving nothing about the
//! isolation the test exists to establish, so there is no mock: three real processes,
//! two real UIDs read back out of `/proc`, and the kernel's own answers.
//!
//! See `tests/support/mod.rs` for how the UIDs are obtained without privilege and for
//! the `AH_REQUIRE_UID_ISOLATION_FIXTURE=1` gate that turns a missing capability into a
//! failure rather than a silent skip.
//!
//! # Every denial is paired with a positive control in the SAME run
//!
//! "the read failed" is satisfied by a pid that does not exist, by a path that is
//! absent, and by a probe that never ran. So:
//!
//! - the agent reads its **own** `/proc/self/environ` and finds a marker it placed;
//! - the agent confirms `/proc/<broker>/status` exists, so the target is alive;
//! - the orchestrator spawns a second, **unhardened** broker at the *same* uid, so
//!   every hardening observation differs in exactly one variable;
//! - and the agent runs the same four kernel-mediated reads against **that** broker, which
//!   is what attributes the denials to the uid rather than to `PR_SET_DUMPABLE(0)`. The
//!   hardened broker is non-dumpable, so its `/proc` entries are `root:root` and
//!   `ptrace_may_access` refuses a reader without `CAP_SYS_PTRACE` — every denial against
//!   it is explained twice over. Only the dumpable same-uid control isolates the uid.

// Unix only, by mechanism: it imports `ah_credential_broker::isolation`, the module
// built on `getuid`, `/proc/<pid>` and `ptrace` (through `libc`), which exists only on
// unix because the library is `#![cfg(unix)]`; and its two-UID walk runs the unix-only
// isolation probe inside an `unshare -U` Linux user namespace (tests/support/mod.rs).
#![cfg(unix)]

mod support;

use ah_config_types::credential_storage::CredentialStorageMode;
use ah_credential_broker::isolation::{CredentialIsolationProfile, Uid};
use support::{AGENT_UID, BROKER_UID, TestLog, require_uid_isolation, run_probe};

#[test]
fn t_broker_not_colocated_with_agent() {
    let mut log = TestLog::new("t_broker_not_colocated_with_agent");
    let Some(unshare) = require_uid_isolation("t_broker_not_colocated_with_agent") else {
        log.line("SKIPPED: no multi-UID user namespace available");
        log.announce();
        return;
    };

    let report = run_probe(&unshare);
    log.report(&report);
    assert_eq!(
        report.exit, 0,
        "the probe must complete; stdout:\n{}\nstderr:\n{}",
        report.stdout, report.stderr
    );
    assert_eq!(
        report.get("probe.complete"),
        "true",
        "a probe that did not reach its last line proves nothing about the lines it did reach"
    );

    // ---- 1. The UIDs are different, and read from the KERNEL --------------
    //
    // Not remembered from the `Command::uid()` call: the claim is "these are two
    // different real uids in the running system", and restating what the test asked
    // for is not an observation.
    assert_eq!(report.get("orchestrator.uid"), "0");
    let broker_uid_from_kernel = report.get("broker.real_uid");
    let agent_self_uid = report.get("agent.self_uid");
    let broker_uid_as_agent_sees_it = report.get("agent.broker_real_uid");
    assert_eq!(
        broker_uid_from_kernel,
        BROKER_UID.to_string(),
        "the broker's real uid, read from /proc/<pid>/status by the orchestrator"
    );
    assert_eq!(
        agent_self_uid,
        AGENT_UID.to_string(),
        "the agent's real uid, read from getuid() in the agent process"
    );
    assert_eq!(
        broker_uid_as_agent_sees_it, broker_uid_from_kernel,
        "the two readers must agree about the broker's uid"
    );
    assert_ne!(
        agent_self_uid, broker_uid_from_kernel,
        "THE co-location claim: the agent and the broker must not share a uid"
    );
    log.line(format!(
        "broker uid={broker_uid_from_kernel} agent uid={agent_self_uid}"
    ));

    // ---- 2. The positive controls, before the denials ---------------------
    assert_eq!(
        report.get("agent.own_marker_found"),
        "true",
        "the agent could not read its OWN environment, so the denials below are \
         consistent with a probe whose read mechanism is broken"
    );
    assert!(
        report.get("agent.own_environ").starts_with("readable:"),
        "own environ: {}",
        report.get("agent.own_environ")
    );
    assert_eq!(
        report.get("agent.broker_alive"),
        "true",
        "the broker was not alive, so every denial below is a denial against a dead pid"
    );

    // ---- 3. The denials: every channel the thesis names -------------------
    //
    // `ptrace`, `/proc/<pid>/mem`, `/proc/<pid>/environ`, `/proc/<pid>/maps`, and the
    // admin socket. The assertion is on the *kind* of failure, not merely that it
    // failed: a `NotFound` would mean the path was absent and the isolation untested,
    // so `PermissionDenied` is what is required.
    for channel in ["broker_environ", "broker_mem", "broker_maps"] {
        let observed = report.get(&format!("agent.{channel}"));
        assert!(
            observed.starts_with("denied:PermissionDenied"),
            "/proc/<broker>/{channel} must be denied with PermissionDenied (not merely \
             absent); observed {observed:?}"
        );
        log.line(format!("{channel}: {observed}"));
    }
    let ptrace = report.get("agent.ptrace_attach");
    assert!(
        ptrace.starts_with("denied:PermissionDenied"),
        "PTRACE_ATTACH from the agent uid must be denied; observed {ptrace:?}"
    );
    // THE POSITIVE CONTROL FOR PTRACE: the same syscall from the same process against a
    // child at its OWN uid must SUCCEED. Without it, the denial above is equally
    // consistent with `ptrace` being unavailable to this process at
    // all — a yama scope of 2, a seccomp filter, or a probe passing the wrong argument.
    //
    // Note WHICH pair is the one-variable one, because this comment used to claim it was
    // this one. `own_child` (uid 4002, dumpable) against the HARDENED broker (uid 4001,
    // NON-dumpable) differs in two things, so it cannot attribute the denial to the uid.
    // `own_child` against the **control** broker (uid 4001, dumpable — step 3b below)
    // differs in exactly one: the target's uid. That pair is what licenses
    // "`ptrace_may_access` decides as it would between two service accounts"; this
    // assertion on its own licenses only "ptrace is available to this process".
    let own_child = report.get("agent.ptrace_own_child");
    assert_eq!(
        own_child, "ATTACHED",
        "the agent must be able to ptrace its own same-uid child, or the denial above \
         says nothing about the broker's uid; observed {own_child:?}"
    );
    // ---- 3b. AND THE SAME FOUR READS AGAINST THE UNHARDENED CONTROL ----------
    //
    // This is what makes the four denials above a statement about the **uid**. The
    // hardened broker is non-dumpable, so `prctl(PR_SET_DUMPABLE, 0)` explains every one
    // of them on its own: it re-owns `/proc/<pid>/*` to `root:root` and it makes
    // `ptrace_may_access` refuse a reader without `CAP_SYS_PTRACE`. Two variables, and
    // this test used to assert the uid.
    //
    // The control broker runs at the SAME uid and does **not** harden — asserted below,
    // from `control.proc_environ_owner`, so "unhardened" is an observation and not a
    // description of the spawn call. Everything else is held fixed: same reader, same
    // process, same syscalls, same namespace. So a `PermissionDenied` here is a denial the
    // **uid** bought, which is what this milestone claims and what M19 will inherit.
    for channel in [
        "control_environ",
        "control_mem",
        "control_maps",
        "control_ptrace_attach",
    ] {
        let observed = report.get(&format!("agent.{channel}"));
        assert!(
            observed.starts_with("denied:PermissionDenied"),
            "{channel}: the kernel must deny this against an UNHARDENED broker at the \
             broker's uid, or the denials above are bought by PR_SET_DUMPABLE rather than \
             by the uid separation this milestone is about; observed {observed:?}"
        );
        log.line(format!("{channel}: {observed}"));
    }
    assert_eq!(
        report.get("agent.control_alive"),
        "true",
        "a denial against a dead control pid proves nothing"
    );
    assert_eq!(
        report.get("agent.control_real_uid"),
        broker_uid_from_kernel,
        "the control must be at the broker's uid, or it varies two things"
    );

    let socket = report.get("agent.admin_socket");
    assert!(
        socket.starts_with("denied:PermissionDenied"),
        "the broker's admin socket must be unreachable from the agent uid; observed {socket:?}"
    );
    let listing = report.get("agent.broker_dir_listing");
    assert!(
        listing.starts_with("denied:PermissionDenied"),
        "the broker's 0700 directory must not be traversable by the agent uid; observed \
         {listing:?}"
    );

    // ---- 4. No channel yielded the credential ----------------------------
    //
    // The denial kinds above are the mechanism; this is the milestone's actual claim.
    // Asserted separately, because a readable channel that happened not to contain the
    // sentinel would satisfy one and not the other.
    for key in [
        "agent.broker_environ",
        "agent.broker_mem",
        "agent.broker_maps",
        "agent.broker_cmdline",
        "agent.admin_socket",
    ] {
        let observed = report.get(key);
        assert!(
            !observed.contains("sentinel=true"),
            "{key} yielded the credential: {observed}"
        );
    }
    assert_eq!(
        report.get("agent.sentinel_in_agent_visible_files"),
        "",
        "the credential turned up in a file the agent's uid can read"
    );
    // The sweep must have actually SWEPT. An empty result over zero files read is not a
    // clean bill; it is a measurement that did not happen — and the first version of this
    // probe walked `/tmp` and timed out, which is the same failure from the other end.
    assert_eq!(
        report.get("agent.sweep_exhausted_budget"),
        "false",
        "the agent's filesystem sweep hit its budget, so its clean result covers less \
         than it claims"
    );
    let files_read: usize = report.get("agent.sweep_files_read").parse().unwrap_or(0);
    assert!(
        files_read >= 2,
        "the sweep read {files_read} files; the orchestrator plants two decoy \
         credential files, so a lower count means the sweep found nothing to read"
    );

    // ---- 5. The hardening pair, one variable changed ----------------------
    //
    // `prctl(PR_SET_DUMPABLE, 0)` re-owns the process's /proc entries to root
    // (proc(5)), which is the same mechanism that stops the core dumper. The control
    // broker runs at the SAME uid and does not harden, so the difference is the
    // hardening and nothing else.
    let hardened_owner = report.get("broker.proc_environ_owner");
    let control_owner = report.get("control.proc_environ_owner");
    assert_eq!(
        report.get("control.real_uid"),
        broker_uid_from_kernel,
        "the control must run at the same uid, or the pair varies two things"
    );
    assert_eq!(
        hardened_owner, "0",
        "a hardened (non-dumpable) process has root-owned /proc entries; observed \
         {hardened_owner:?}"
    );
    assert_eq!(
        control_owner, broker_uid_from_kernel,
        "the unhardened control must show its own uid, or the assertion above holds for \
         a reason unrelated to hardening; observed {control_owner:?}"
    );
    assert_eq!(
        report.get("broker.core_limit"),
        "0",
        "the hardened broker's RLIMIT_CORE soft limit, from /proc/<pid>/limits"
    );
    assert_ne!(
        report.get("control.core_limit"),
        "0",
        "the control's core limit must differ, or `setrlimit(RLIMIT_CORE, 0)` is not what \
         produced the 0 above"
    );
    log.line(format!(
        "hardened /proc owner={hardened_owner} core={} | control owner={control_owner} core={}",
        report.get("broker.core_limit"),
        report.get("control.core_limit")
    ));

    // ---- 6. And the crash-dump stage -------------------------------------
    //
    // Supporting rather than decisive, and labelled as such: on a host whose
    // `core_pattern` pipes to a collector, no file appears in the cwd regardless, so a
    // clean result here is consistent with a vacuous check. The decisive observations
    // are the two pairs above.
    assert_eq!(
        report.get("scratch.sentinel_in_any_file"),
        "false",
        "the aborted broker left the credential in a file"
    );
    assert_eq!(report.get("scratch.core_files"), "0");

    // ---- 7. The policy side of the same claim ----------------------------
    //
    // The profile that describes what the probe just measured must ESTABLISH, and the
    // same profile with the two uids collapsed must be REFUSED. Without this, the
    // milestone has a measurement and no enforcement.
    let measured = CredentialIsolationProfile {
        broker_uid: Uid(BROKER_UID),
        agent_uid: Uid(AGENT_UID),
        storage_mode: CredentialStorageMode::BrokerOnly,
        core_dumps_disabled: report.get("broker.core_limit") == "0",
        broker_dumpable: report.get("broker.proc_environ_owner") != "0",
        admin_socket_dir: Some("broker/admin.sock".to_string()),
        admin_socket_readers: vec![Uid(BROKER_UID)],
    };
    let witness = measured
        .establish()
        .expect("the profile the probe just measured must establish");
    assert_eq!(witness.broker_uid(), Uid(BROKER_UID));
    assert_eq!(witness.agent_uid(), Uid(AGENT_UID));
    let mut colocated = measured.clone();
    colocated.agent_uid = colocated.broker_uid;
    assert_eq!(
        colocated.establish().expect_err("a single-UID launch must be refused").id(),
        "broker_colocated_with_agent"
    );

    log.line("PASS");
    log.announce();
}

/// The **enforcement** half, which runs everywhere — including where the two-UID walk
/// cannot.
///
/// The walk proves the kernel denies the reads when the uids differ. This proves the
/// launcher refuses to *be* in the co-located configuration in the first place, which
/// is deliverable 3 (*"Single-UID launch forbidden for third-party grants"*). Keeping
/// them in one file and gating only the walk is deliberate: a platform without user
/// namespaces still gets the refusal tested.
#[test]
fn a_single_uid_launch_cannot_produce_an_isolation_witness() {
    let mut log = TestLog::new("a_single_uid_launch_cannot_produce_an_isolation_witness");
    // The configuration `llm-api-proxy raw-tls-mitm-launch … -- <child>` produces
    // today: one process tree, one uid, and whatever the host's default dump settings
    // are.
    let colocated = CredentialIsolationProfile {
        broker_uid: Uid(1000),
        agent_uid: Uid(1000),
        storage_mode: CredentialStorageMode::BrokerOnly,
        core_dumps_disabled: false,
        broker_dumpable: true,
        admin_socket_dir: Some("/tmp/proxy/admin.sock".to_string()),
        admin_socket_readers: vec![Uid(1000)],
    };
    let refusal = colocated.establish().expect_err("same-uid launch refused");
    assert_eq!(refusal.id(), "broker_colocated_with_agent");
    log.line(format!("refusal: {refusal}"));

    // The positive control, ONE variable changed: give the broker its own uid and fix
    // the two dump facts, and the same launch establishes. Without it, the refusal
    // above is consistent with a function that refuses every profile.
    let isolated = CredentialIsolationProfile {
        broker_uid: Uid(1001),
        agent_uid: Uid(1000),
        core_dumps_disabled: true,
        broker_dumpable: false,
        admin_socket_readers: vec![Uid(1001)],
        ..colocated
    };
    isolated.establish().expect("an isolated launch establishes");

    // ---- The CONFIGURATION half of deliverable 3 ---------------------------
    //
    // The profile above refuses a co-located *launch*. This refuses a configuration that
    // asks for one: `credentials.broker-isolation = false` under a grant. Both are
    // needed — the profile is what the launcher checks, and the floor is what an
    // operator can write down — and the floor half had no fixture until the census's own
    // prediction said so.
    {
        use ah_config_types::policy_floor::{
            ConfigScopeTier, KeyRequest, ScopeRef, SecurityCriticalKey, SecurityValue,
            SessionPolicy, apply_policy_floor,
        };
        let request = KeyRequest {
            key: SecurityCriticalKey::CredentialsBrokerIsolation,
            history: vec![(
                // The **user** scope: the strongest scope a developer has. "Single-UID
                // launch forbidden" has to hold against an explicit request from it,
                // not merely against a hostile repository.
                ScopeRef::new("user", ConfigScopeTier::Configured),
                SecurityValue::Bool(false),
            )],
        };
        let refusal =
            apply_policy_floor(std::slice::from_ref(&request), SessionPolicy::THIRD_PARTY)
                .into_result()
                .expect_err("a single-UID launch must be refused under a grant");
        assert_eq!(refusal.kind.id(), "third_party_single_uid_launch_forbidden");
        log.line(format!("floor refusal: {refusal}"));

        // The positive control, ONE variable changed: no grant, and the same request from
        // the same scope is honoured — an ordinary local session does not run a separate
        // broker account, so refusing this unconditionally would break every local run.
        let honoured = apply_policy_floor(&[request], SessionPolicy::UNRESTRICTED);
        honoured.into_result().expect("no grant: the request stands");
        assert_eq!(
            honoured
                .row(SecurityCriticalKey::CredentialsBrokerIsolation)
                .and_then(|row| row.effective.as_ref()),
            Some(&SecurityValue::Bool(false)),
            "without a grant the request must be honoured, not clamped"
        );

        // And an ABSENT key under a grant is pinned to `true` rather than refused: a
        // schema default nobody wrote is not a request.
        let absent = KeyRequest::unset(SecurityCriticalKey::CredentialsBrokerIsolation);
        let pinned = apply_policy_floor(&[absent], SessionPolicy::THIRD_PARTY);
        pinned.into_result().expect("an absent key is pinned, not refused");
        assert_eq!(
            pinned
                .row(SecurityCriticalKey::CredentialsBrokerIsolation)
                .and_then(|row| row.effective.as_ref()),
            Some(&SecurityValue::Bool(true)),
            "a grant must pin broker isolation ON when nothing asked otherwise"
        );
    }

    log.line("PASS");
    log.announce();
}
