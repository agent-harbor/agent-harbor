// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M20** named verification tests `t_smoke_capture_preset_refused_under_grant`
//! and `t_third_party_sentinel_sweep`.
//!
//! # Why these are subprocess tests
//!
//! Both claims are about the **launch path**, not about a function. M16's census row
//! `LP04` is the precedent: the trust-class resolver was fully covered and the
//! *call site that turns the decision into a launch outcome* had no probe at all,
//! so a `.unwrap_or_else(…)` there kept a 673-test suite green. The same shape
//! applies here twice over — `PlaintextArtifactDir::resolve` is swept in
//! `ah-config-types`, and what no unit test can reach is whether the launcher calls
//! it before it creates `plaintext/`.
//!
//! # The sweep's sentinel is generated at run time
//!
//! Per M18: a `&'static str` sentinel is inside every binary that mentions it, so a
//! filesystem sweep for it hits the test binary's own `.rodata` — and a sweep
//! written to tolerate that hit tolerates the real leak too. Both tests below use
//! `ah_credential_broker::uid_isolation::fresh_sentinel`, whose entropy is the
//! nanosecond clock plus the pid and therefore cannot appear in any compiled
//! artifact.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::{Command, Output};
#[cfg(unix)]
use std::time::Instant;

/// The child command the launcher would run. Several cases below never reach it —
/// they must refuse first — and the ones that do need it to exist and exit.
const CHILD: &str = "/bin/sh";

/// Build a `raw-tls-mitm-launch` invocation.
///
/// `grant` is set or **explicitly removed**, never merely left alone: inherited
/// environment must not decide the answer.
fn launch(out_dir: &Path, grant: Option<&str>, extra: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    cmd.args(["raw-tls-mitm-launch", "--origin", "127.0.0.1:8443"])
        .arg("--out-dir")
        .arg(out_dir)
        .args(extra)
        .arg("--")
        .arg(CHILD)
        .args(["-c", "exit 0"]);
    match grant {
        Some(v) => cmd.env("AH_THIRD_PARTY_GRANT", v),
        None => cmd.env_remove("AH_THIRD_PARTY_GRANT"),
    };
    cmd.reliable_output().expect("the launcher binary runs")
}

fn entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// **M20 named test.** *"Reusing a smoke/test capture preset under a third-party
/// grant fails at config validation or boot and never writes a plaintext
/// artifact."*
///
/// The "smoke/test capture preset" in this codebase is not a named config object —
/// `LLM-API-Proxy-MITM.milestones.org` M1 describes it as a hazard and no `preset`
/// type exists. What it *is*, concretely, is the shape two production callers used
/// before M20: `plaintext_dir: Some(out_dir.join("plaintext"))`, passed
/// unconditionally. So the preset's shape is `--plaintext-artifacts`, and this test
/// asks for it under a grant.
#[test]
fn t_smoke_capture_preset_refused_under_grant() {
    // ---- 1. The load-bearing case ----
    let dir = tempfile::tempdir().expect("tempdir");
    let out = launch(dir.path(), Some("1"), &["--plaintext-artifacts"]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !out.status.success(),
        "a plaintext-writing capture preset under a grant MUST fail the launch; stdout={} \
         stderr={stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    // The refusal must be THE refusal, not any failure: a test that checked only the
    // exit code would pass against a binary that cannot start for any reason.
    // This release refuses the launch under the grant before its data handling
    // is resolved: `third_party_launch_refused`, naming the profile.
    assert!(
        stderr.contains("third_party_launch_refused: third_party_native_minimal_v1"),
        "the refusal must be this release's third-party refusal, got: {stderr}"
    );

    // ---- 2. AND NEVER WRITES A PLAINTEXT ARTIFACT ----
    //
    // Counted, not inferred. `plaintext/` is created by `PlaintextRecorder::new`,
    // which is downstream of the resolved value, so a refusal placed after it would
    // leave the directory behind — which is M16's CA-private-key defect in another
    // costume.
    assert!(
        !dir.path().join("plaintext").exists(),
        "a refused launch created plaintext/: {:?}",
        entries(dir.path())
    );
    assert!(
        entries(dir.path()).is_empty(),
        "a refused launch left files behind: {:?}",
        entries(dir.path())
    );

    // ---- 3. THE PRECEDENCE PAIR ----
    //
    // The invocation above fails TWO checks: this one, and the isolation gate (a
    // granted session with no broker is co-located). Nothing between them has a
    // side effect, so the ordering is observable only through which refusal wins.
    // The control changes exactly one variable — it drops `--plaintext-artifacts` —
    // and the LATER refusal must then speak.
    let dir2 = tempfile::tempdir().expect("tempdir");
    let later = launch(dir2.path(), Some("1"), &[]);
    let later_stderr = String::from_utf8_lossy(&later.stderr).into_owned();
    assert!(!later.status.success());
    assert!(
        later_stderr.contains("third_party_launch_refused: third_party_native_minimal_v1"),
        "with the plaintext request dropped, the isolation gate must be the check that \
         speaks: {later_stderr}"
    );
    assert!(
        !later_stderr.contains("plaintext_writer_forbidden"),
        "a session that did not ask for plaintext artifacts must not be refused for them: \
         {later_stderr}"
    );
    // And the mirror, which is what makes this a precedence claim rather than two
    // independent refusals: the case in step 1 must NOT have reached the isolation
    // gate.
    assert!(
        !stderr.contains("broker_colocated_with_agent"),
        "the config-validation refusal must win over the later isolation gate: {stderr}"
    );

    // ---- 4. THE POSITIVE CONTROL, ONE VARIABLE CHANGED ----
    //
    // Same flag, no grant: the writer is permitted and the launch gets PAST config
    // validation. Without this, step 1 is equally consistent with a launcher that
    // refuses `--plaintext-artifacts` unconditionally — and the whole point of the
    // deliverable is that the writer still exists for a trusted-local session.
    let dir3 = tempfile::tempdir().expect("tempdir");
    let permitted = launch(dir3.path(), None, &["--plaintext-artifacts"]);
    let permitted_stderr = String::from_utf8_lossy(&permitted.stderr).into_owned();
    assert!(
        !permitted_stderr.contains("plaintext_writer_forbidden"),
        "a trusted-local session asking for plaintext artifacts must NOT be refused for \
         them: {permitted_stderr}"
    );
    assert!(
        !permitted_stderr.contains("broker_colocated_with_agent"),
        "a session with no grant must not hit the isolation gate: {permitted_stderr}"
    );
    // It still fails — `--route` is missing — which is the next check in order and
    // pins the position of this one the same way M16's test pins the trust class.
    assert!(
        permitted_stderr.contains("--route"),
        "with config validation passed, the NEXT check must be the one that speaks: \
         {permitted_stderr}"
    );

    // ---- 5. AND THE ARTEFACT CONTROL ----
    //
    // Steps 2's "nothing was created" is a count of an absent artefact, so it is
    // satisfied by a launcher that never creates one. This invocation supplies
    // `--route`, which is the last gate before `create_dir_all` + `generate_ca`, and
    // counts what lands.
    let dir4 = tempfile::tempdir().expect("tempdir");
    let wrote = launch(
        dir4.path(),
        None,
        &[
            "--plaintext-artifacts",
            "--route",
            "api.test.local=https://127.0.0.1:1",
        ],
    );
    let wrote_entries = entries(dir4.path());
    assert!(
        wrote_entries.iter().any(|name| name == "ca.pem"),
        "a launch that passes every gate must write the CA certificate, or the zero-entry \
         assertions above are vacuous; got {wrote_entries:?} stderr={}",
        String::from_utf8_lossy(&wrote.stderr)
    );

    // ---- 6. THE MARKER CLASSIFIER ERRS TOWARD THE STRICT CLASS ----
    //
    // A marker spelling nobody anticipated must refuse, not permit. This is the
    // conjunct that makes "grant-bound" true for a value the author did not think
    // of.
    for marker in ["1", "true", "yes", "on", "grant-7", "2"] {
        let d = tempfile::tempdir().expect("tempdir");
        let out = launch(d.path(), Some(marker), &["--plaintext-artifacts"]);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            err.contains("third_party_launch_refused: third_party_native_minimal_v1"),
            "marker {marker:?} must be read as a grant in force: {err}"
        );
        assert!(!d.path().join("plaintext").exists(), "marker {marker:?}");
    }
    // And the explicitly-falsy spellings do NOT refuse, so the loop above is about
    // the classifier rather than about everything non-empty refusing.
    for marker in ["", "0", "false", "no", "off"] {
        let d = tempfile::tempdir().expect("tempdir");
        let out = launch(d.path(), Some(marker), &["--plaintext-artifacts"]);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            !err.contains("plaintext_writer_forbidden"),
            "marker {marker:?} must read as no grant: {err}"
        );
    }
}

/// **M20 named test.** *"A Mode B session with sensitive sentinel payloads leaves
/// no sentinel in logs, traces, AHR files, plaintext/ directories, crash reports or
/// capture metadata."*
///
/// # This is an OPEN domain, so the sweep is driven from STAGE ENUMERATION
///
/// There is no set of "all the places a payload could escape" to enumerate by
/// inspection, and the standard's answer for an open domain is explicit: *"list the
/// stages the input passes through and ask which have **no** fixture at all."* Those
/// stages are already a **type** —
/// [`ah_credential_broker::escape::EscapeStage`] — so this test drives
/// `EscapeStage::ALL` through an exhaustive `match`, which means a stage added
/// without a probe here does not compile.
///
/// # The budget is reported, because an empty result over zero files is not a clean bill
///
/// The sweep reports a **file count, a byte count and a wall clock**, and asserts
/// that it read something. M19's own entry records the same discipline for the same
/// reason.
///
/// Unix-only, as are `SweepBudget` and `sweep`: the instrument is
/// `ah_credential_broker` (`EscapeStage`, `contains_sentinel`, `fresh_sentinel`),
/// whose library is `#![cfg(unix)]` and which this crate depends on only under
/// `cfg(unix)`. The Windows half of the grant refusal is
/// `t_smoke_capture_preset_refused_under_grant`, which runs everywhere.
#[cfg(unix)]
#[test]
fn t_third_party_sentinel_sweep() {
    use ah_credential_broker::escape::{EscapeStage, contains_sentinel};
    use ah_credential_broker::uid_isolation::fresh_sentinel;

    let sentinel = fresh_sentinel("m20-sweep");
    // The premise, asserted rather than assumed: this value is not in the test
    // binary. If it were, every "not found" below would be measured against a
    // haystack that already contains the needle.
    let own_exe = std::fs::read(std::env::current_exe().expect("current_exe"))
        .expect("read this test binary");
    assert!(
        !contains_sentinel(&own_exe, &sentinel),
        "a run-time sentinel must not appear in the test binary; a compiled-in one would, and \
         a sweep written to tolerate that would tolerate the real leak"
    );

    let dir = tempfile::tempdir().expect("tempdir");

    // ---- PART A: the Mode B launch ----
    //
    // It carries the sentinel as a declared secret and it is REFUSED — this
    // launcher cannot serve a grant without a broker — and that refusal is itself
    // one of the stages under test: a refusal that renders its own inputs puts the
    // secret in a log.
    let out = launch(
        dir.path(),
        Some("1"),
        &[
            "--secret-shield-mode",
            "strict",
            "--shield-secret",
            &sentinel,
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    // The refused Mode B launch wrote NOTHING, which is the strongest statement
    // available about a session that never started.
    assert!(
        entries(dir.path()).is_empty(),
        "a refused Mode B launch left files behind: {:?}",
        entries(dir.path())
    );

    // ---- PART B: a tree the sweep can actually READ ----
    //
    // THIS PART EXISTS BECAUSE OF A DEFECT IN THE FIRST VERSION OF THIS TEST. The
    // sweep ran over the refused launch's `--out-dir` only, which is empty by
    // construction, and reported `read 0 files / 0 bytes` — an empty result over
    // zero files, which the campaign standard names explicitly as "not a clean
    // bill". The clean verdict was a statement about the sweep, not about any tree.
    // It passed, and the only thing that would have caught it was reading the
    // reported figures, which is why they are reported.
    //
    // So the sweep is given a tree with real artifacts in it: a TRUSTED-LOCAL
    // launch, with the same sentinel declared and `--plaintext-artifacts` asked
    // for, which gets past every gate and writes a CA certificate, `launcher.json`,
    // `captures.ndjson` and `plaintext/`. One variable separates it from Part A —
    // the grant marker — so the pair is also what shows the writer exists at all.
    let trusted = tempfile::tempdir().expect("tempdir");
    let trusted_out = launch(
        trusted.path(),
        None,
        &[
            "--secret-shield-mode",
            "strict",
            "--shield-secret",
            &sentinel,
            "--plaintext-artifacts",
            "--route",
            "api.test.local=https://127.0.0.1:1",
        ],
    );
    let trusted_stdout = String::from_utf8_lossy(&trusted_out.stdout).into_owned();
    let trusted_stderr = String::from_utf8_lossy(&trusted_out.stderr).into_owned();
    assert!(
        entries(trusted.path()).iter().any(|name| name == "ca.pem"),
        "the trusted-local launch must write real artifacts, or the sweep below reads nothing \
         and its clean result is about the sweep; got {:?} stderr={trusted_stderr}",
        entries(trusted.path())
    );

    // ---- THE STAGES, from the type ----
    //
    // Each arm says how this fixture covers that stage, or why it cannot. An arm
    // that cannot is a disclosure, not a skip: it names the reason in the message.
    let mut covered: Vec<&'static str> = Vec::new();
    let mut not_covered_here: Vec<(&'static str, &'static str)> = Vec::new();
    for stage in EscapeStage::ALL {
        match stage {
            // The launcher's own diagnostics. A refusal that echoed the secret it
            // was handed would put it here, and this is the one stage this
            // fixture's own process can observe directly.
            EscapeStage::LogOrTrace => {
                // BOTH launches: the refused one, whose diagnostic is the risky
                // one, and the accepted one, which runs far enough to print its
                // artifact paths and to build the shielding runtime.
                for (what, text) in [
                    ("mode-b stdout", &stdout),
                    ("mode-b stderr", &stderr),
                    ("trusted stdout", &trusted_stdout),
                    ("trusted stderr", &trusted_stderr),
                ] {
                    assert!(
                        !contains_sentinel(text.as_bytes(), &sentinel),
                        "the sentinel reached the launcher's {what}: {text}"
                    );
                }
                covered.push(stage.id());
            }
            // DISCLOSED, not covered — and this arm CLAIMED all three as COVERED
            // until M20's independent verification read each stage's own
            // definition against the tree the sweep walks. That was a refusal
            // credited to the wrong stage, three times over, in the same `match`
            // that applies the rule correctly to `CapturePlaintextArtifact` four
            // arms down. The old justification was "`captures.ndjson`,
            // `launcher.json`, `child.std*.log` and any core file all live under
            // `--out-dir`, which the filesystem sweep below walks in full, on a
            // tree that really has them." Two of the three stages are not about
            // anything under `--out-dir`, and the third's artefact does not exist
            // in either tree:
            //
            // - `CrashDump` is "a core dump of the broker". Where a core file
            //   lands is decided by `/proc/sys/kernel/core_pattern`, not by
            //   `--out-dir`, and neither launch here dumps core — so a clean sweep
            //   of these two trees is a statement about trees that contain no core
            //   file.
            // - `AgentHomeProjection` is "the projected copy under
            //   `$AH_HOME/agents/<agent>/…`" — a different directory entirely. The
            //   old comment credited it to `child.std*.log`, which is not what the
            //   stage names.
            // - `NativeCredentialFile` is "a native credential file the provider's
            //   own CLI reads (`~/.claude/.credentials.json`,
            //   `~/.gemini/oauth_creds.json`, …)" — under `$HOME`, never under
            //   `--out-dir`.
            //
            // "The sweep would have read it if it had existed" is a conditional,
            // not an observation, and the campaign standard is explicit that an
            // empty result over a tree that does not contain the artefact is not a
            // clean bill. So this fixture covers ONE stage and discloses THIRTEEN,
            // and the reported figure says so.
            EscapeStage::CrashDump => not_covered_here.push((
                stage.id(),
                "neither launch here dumps core, and `core_pattern` decides where a core file \
                 lands rather than --out-dir; needs a live broker and a forced abort",
            )),
            EscapeStage::AgentHomeProjection => not_covered_here.push((
                stage.id(),
                "$AH_HOME/agents/<agent>/ is not under --out-dir and is not swept here; the \
                 grant floor's ThirdPartyNativeCredentialProjectionForbidden pin is what \
                 closes it, swept by ah-config-types' policy-floor tests",
            )),
            EscapeStage::NativeCredentialFile => not_covered_here.push((
                stage.id(),
                "~/.claude/.credentials.json and its siblings live under $HOME, not under \
                 --out-dir, and are not swept here",
            )),
            // DISCLOSED, not covered here, and the distinction is exact: this
            // fixture creates `plaintext/` (Part B asks for it) and sweeps it, but
            // no provider exchange happens, so the directory is EMPTY and a clean
            // result says nothing about its CONTENTS. The test that does cover the
            // contents is `raw_tls_mitm::test_ahr_persists_shielded_form_only`,
            // which drives a real exchange with a declared secret and asserts the
            // plaintext artifacts hold the SHIELDED form only. Claiming this stage
            // here would be a refusal credited to the wrong stage.
            EscapeStage::CapturePlaintextArtifact => not_covered_here.push((
                stage.id(),
                "`plaintext/` is created and swept here but no exchange writes into it; the \
                 contents are covered by raw_tls_mitm::test_ahr_persists_shielded_form_only",
            )),
            // The agent's own environment block: this fixture's launch never
            // reaches a child, so there is no agent process to read. Covered by
            // `t_a_granted_session_runs_the_broker_under_its_own_account`, which has
            // a real agent at a real uid and emits `sentinel_in_own_environ`.
            EscapeStage::AgentEnvironment => not_covered_here.push((
                stage.id(),
                "no agent child is reached here; covered by \
                 t_a_granted_session_runs_the_broker_under_its_own_account",
            )),
            // The broker's own process state and its admin socket need two real
            // uids and a live broker.
            EscapeStage::BrokerProcEnviron
            | EscapeStage::BrokerProcessMemory
            | EscapeStage::BrokerProcMaps
            | EscapeStage::AdminSocket => not_covered_here.push((
                stage.id(),
                "needs two real uids and a live broker; covered by \
                 t_a_granted_session_runs_the_broker_under_its_own_account",
            )),
            // The three data paths the egress allowlist closes. They need a served
            // session with a tool surface.
            EscapeStage::SiteWriteback
            | EscapeStage::CrossConnectorRequest
            | EscapeStage::ToolResult => not_covered_here.push((
                stage.id(),
                "needs a served Mode B tool surface; the egress allowlist that closes \
                 these is swept by ah-credential-broker's destination tests",
            )),
            // The connector broker's answers: no connector broker
            // or upstream runs here.
            EscapeStage::UpstreamResponseEcho => not_covered_here.push((
                stage.id(),
                "needs a connector egress broker and an upstream that reflects the credential; \
                 covered by connector_egress_broker::\
                 an_upstream_that_reflects_the_credential_does_not_hand_it_to_the_client",
            )),
        }
    }
    // The split is exhaustive over the type, and it is asserted as a partition so a
    // stage cannot be silently absent from both lists.
    assert_eq!(
        covered.len() + not_covered_here.len(),
        EscapeStage::ALL.len(),
        "every stage must be either covered here or disclosed as covered elsewhere"
    );
    assert_eq!(EscapeStage::ALL.len(), 14);
    // THE SPLIT ITSELF IS PINNED, not just the partition. Without this, three
    // stages could drift back into `covered` — which is exactly what had happened
    // — and the partition assertion above would still pass, because it only checks
    // that the two lists sum to 14. A reader of this fixture's reported figure is
    // entitled to a number that cannot move without a test failing.
    assert_eq!(
        covered,
        vec![EscapeStage::LogOrTrace.id()],
        "this fixture covers exactly one stage: the launcher's own stdout/stderr. \
         Anything else listed here must be backed by an artefact that exists in one \
         of the two swept trees."
    );
    assert_eq!(not_covered_here.len(), 13);

    // ---- THE FILESYSTEM SWEEP, WITH A REPORTED BUDGET ----
    let started = Instant::now();
    let mut budget = SweepBudget::default();
    let mut hits = sweep(dir.path(), &sentinel, 0, &mut budget);
    hits.extend(sweep(trusted.path(), &sentinel, 0, &mut budget));
    let elapsed = started.elapsed();

    // Reported before asserted, so a run that swept less than it meant to says so.
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "t_third_party_sentinel_sweep: swept 2 roots, read {} files / {} bytes in {:?} \
             (budget exhausted: {}); stages covered here {}, disclosed elsewhere {}; mode-b \
             launch exit {:?}, trusted-local launch exit {:?}",
            budget.files,
            budget.bytes,
            elapsed,
            budget.exhausted,
            covered.len(),
            not_covered_here.len(),
            out.status.code(),
            trusted_out.status.code()
        );
        for (stage, why) in &not_covered_here {
            eprintln!("  stage {stage}: {why}");
        }
    }
    assert!(
        !budget.exhausted,
        "the sweep hit its budget, so its clean result covers less than it claims"
    );
    // THE FIGURE THE FIRST VERSION OF THIS TEST DID NOT ASSERT. `read 0 files` is a
    // measurement that did not happen, and `hits.is_empty()` is satisfied by it.
    // Three is the floor: the trusted-local launch writes `ca.pem`, `launcher.json`
    // and `captures.ndjson` (the CA key stays in the proxy process, RLP-AREQ3).
    assert!(
        budget.files >= 3,
        "the sweep read {} files; an empty result over too few files is not a clean bill",
        budget.files
    );
    assert!(
        budget.bytes > 0,
        "the sweep read {} bytes; a file count without a byte count can be satisfied by \
         empty files",
        budget.bytes
    );
    assert!(
        hits.is_empty(),
        "the sentinel turned up in {hits:?} — the Mode B no-store claim is false"
    );

    // ---- THE SWEEP'S OWN POSITIVE CONTROL ----
    //
    // `hits.is_empty()` passes equally well against a sweep that reads nothing, so
    // the detector is handed a deliberately-wrong input: a file that DOES contain
    // the sentinel, in the same tree, found by the same call.
    // The control sweeps the SAME TWO ROOTS as the real sweep above. Sweeping only
    // one of them is how the first run of this control compared the wrong
    // quantities: it read 1 file against the real sweep's 6 and failed its own
    // strictly-more assertion against a correct sweep.
    let planted = trusted.path().join("planted-decoy.txt");
    std::fs::write(&planted, format!("prefix{sentinel}suffix")).expect("plant");
    let mut control_budget = SweepBudget::default();
    let mut control_hits = sweep(dir.path(), &sentinel, 0, &mut control_budget);
    control_hits.extend(sweep(trusted.path(), &sentinel, 0, &mut control_budget));
    assert_eq!(
        control_hits.len(),
        1,
        "the sweep must find a planted sentinel, or its clean result above is a statement \
         about the sweep and not about the tree; found {control_hits:?}"
    );
    assert!(control_hits[0].ends_with("planted-decoy.txt"));
    assert_eq!(
        control_budget.files,
        budget.files + 1,
        "the control must read EXACTLY one file more than the real sweep, because it added \
         exactly one; a looser bound would tolerate a control that walked a different tree"
    );
    std::fs::remove_file(&planted).expect("unplant");

    // And a NEAR MISS is not a hit: a scanner that matched a prefix would also
    // match a redacted value.
    let near = trusted.path().join("near-miss.txt");
    let mut altered = sentinel.clone();
    altered.pop();
    altered.push('X');
    std::fs::write(&near, &altered).expect("plant near miss");
    let mut near_budget = SweepBudget::default();
    let mut near_hits = sweep(dir.path(), &sentinel, 0, &mut near_budget);
    near_hits.extend(sweep(trusted.path(), &sentinel, 0, &mut near_budget));
    assert!(
        near_hits.is_empty(),
        "a near miss must not be reported as a leak: {near_hits:?}"
    );
    // And it WAS read, so the clean verdict is about the content rather than about
    // a file the sweep skipped.
    assert_eq!(near_budget.files, budget.files + 1);
}

/// The sweep's bound: a file count, a byte count **and** a wall clock.
///
/// All three, not one: a count alone is unbounded in time on a contended
/// filesystem, a clock alone lets a fast filesystem be walked without limit, and a
/// byte count is what makes the report say how much was actually read rather than
/// how many files were opened. Census axis 4 applied to the instrument — a walker
/// over a tree somebody else controls needs a bound, and "the tree is small" is a
/// property of today's fixture rather than of the code.
#[cfg(unix)]
struct SweepBudget {
    files: usize,
    bytes: u64,
    deadline: Instant,
    exhausted: bool,
}

#[cfg(unix)]
impl Default for SweepBudget {
    fn default() -> Self {
        Self {
            files: 0,
            bytes: 0,
            deadline: Instant::now() + std::time::Duration::from_secs(20),
            exhausted: false,
        }
    }
}

#[cfg(unix)]
impl SweepBudget {
    const MAX_FILES: usize = 20_000;
    const MAX_BYTES: u64 = 256 * 1024 * 1024;

    fn spend(&mut self, len: u64) -> bool {
        if self.files >= Self::MAX_FILES
            || self.bytes.saturating_add(len) > Self::MAX_BYTES
            || Instant::now() > self.deadline
        {
            self.exhausted = true;
            return false;
        }
        self.files += 1;
        self.bytes = self.bytes.saturating_add(len);
        true
    }
}

/// Every path under `root` whose bytes contain the sentinel, in any encoding
/// `contains_sentinel` recognises.
///
/// Returns the **list**, not a count: *"a count is a claim; a list is checkable"*,
/// and a reader of a failure needs to know which file.
#[cfg(unix)]
fn sweep(root: &Path, sentinel: &str, depth: usize, budget: &mut SweepBudget) -> Vec<String> {
    const MAX_DEPTH: usize = 12;
    let mut hits = Vec::new();
    if depth > MAX_DEPTH {
        budget.exhausted = true;
        return hits;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return hits;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        // A symlink is not followed: a sweep that followed one could walk out of
        // the tree it is bounding, which is the same TOCTOU shape the shielding
        // loader's open-time check exists for.
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            hits.extend(sweep(&path, sentinel, depth + 1, budget));
        } else if meta.is_file() {
            if !budget.spend(meta.len()) {
                return hits;
            }
            if let Ok(bytes) = std::fs::read(&path) {
                if ah_credential_broker::escape::contains_sentinel(&bytes, sentinel) {
                    hits.push(path.display().to_string());
                }
            }
        }
    }
    hits
}

/// **The construction site, not the decision.**
///
/// `PlaintextArtifactDir::resolve` is swept in `ah-config-types` and the launcher's
/// use of it is covered by `t_smoke_capture_preset_refused_under_grant`. What
/// neither reaches is `TlsMitmProxy::bind`'s *construction* of the recorder from
/// the resolved value — and census row `X06int` proved the gap rather than
/// suggesting it: replacing
///
/// ```ignore
/// match config.plaintext_artifacts.as_ref() { Some(r) => Some(..), None => None }
/// ```
///
/// with a form that constructs a recorder unconditionally, falling back to a
/// temporary directory, **SURVIVED** both the lib suite and the launcher test. It
/// survived for a reason worth stating: the launcher refuses a granted session at
/// config-validation time, *above* `bind`, so no launcher-level fixture can ever
/// reach the construction site at all; and the mutation's fallback wrote outside the
/// `--out-dir` the launcher test watches.
///
/// # Why this asserts a SNAPSHOT rather than one path
///
/// Asserting `!temp_dir().join("ah-mitm-plaintext").exists()` would be a test
/// written against one specific mutation — an enumerated-mutation test, which is
/// the thing a census exists to replace. The general property is *"with no
/// resolved directory, binding creates nothing anywhere"*, so the fixture snapshots
/// the two directories a recorder could plausibly be pointed at — the config's own
/// output directory and the process temporary directory — and requires both to be
/// byte-for-byte unchanged across the bind.
///
/// # Why the body runs in a child process
///
/// The process temporary directory is shared by every test that runs at the same
/// time, and their directories come and go in it. So the test runs itself again with
/// a temporary directory of its own: there, only this test creates anything. The
/// environment is set on the child alone, never in the process other tests share.
///
/// `PlaintextRecorder::new` calls `create_dir_all` **at bind time**, before any
/// exchange, which is what makes the snapshot sufficient and lets this test avoid
/// standing up an upstream.
#[tokio::test]
async fn t_binding_without_a_resolved_directory_creates_nothing() {
    const NAME: &str = "t_binding_without_a_resolved_directory_creates_nothing";
    /// Set on the child only: the temporary directory it was given.
    const OWN_TEMP: &str = "AH_TEST_BIND_CREATES_NOTHING_TEMP";

    let Some(own_temp) = std::env::var_os(OWN_TEMP) else {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut child = Command::new(std::env::current_exe().expect("test executable"));
        child
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(OWN_TEMP, temp.path());
        // Unix reads the first, Windows the other two.
        for variable in ["TMPDIR", "TMP", "TEMP"] {
            child.env(variable, temp.path());
        }
        let out = child.reliable_output().expect("the test executable runs");
        let stdout = String::from_utf8_lossy(&out.stdout);
        // A name that matches no test also exits 0, so the count is asserted too.
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "the test in its own temporary directory: {}\n{stdout}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    };
    // Without this, a child that still used the shared directory would go unnoticed.
    assert_eq!(
        std::env::temp_dir(),
        Path::new(&own_temp),
        "the child must use the temporary directory it was given"
    );

    use llm_api_proxy::mitm::{
        MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, write_ca_to_dir,
    };
    use std::collections::BTreeSet;

    fn entry_set(dir: &Path) -> BTreeSet<String> {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    let out = tempfile::tempdir().expect("tempdir");
    let ca = generate_ca("ah-m20-no-plaintext-ca").expect("generate ca");
    let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, out.path()).expect("write ca");

    let temp_root = std::env::temp_dir();
    let out_before = entry_set(out.path());
    let temp_before = entry_set(&temp_root);

    let proxy = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path,
        ca_key_path,
        routes: std::iter::once((
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: "https://127.0.0.1:1".to_string(),
                custom_backend_base_url: None,
            },
        ))
        .collect(),
        upstream_ca_cert_path: None,
        enable_http2: false,
        capture_tx: None,
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        // THE ONE VARIABLE. A `third_party_no_store` session holds no value of the
        // type that could go here.
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind with no plaintext directory");

    assert_eq!(
        entry_set(out.path()),
        out_before,
        "binding with no resolved plaintext directory created something in --out-dir"
    );
    assert_eq!(
        entry_set(&temp_root),
        temp_before,
        "binding with no resolved plaintext directory created something in {}",
        temp_root.display()
    );
    drop(proxy);

    // ---- THE POSITIVE CONTROL, ONE VARIABLE CHANGED ----
    //
    // Without it, both assertions above are satisfied by a `bind` that never creates
    // a directory under any circumstances — which would make the whole deliverable
    // vacuous rather than enforced. The same bind WITH a resolved directory must
    // create exactly that directory, and the witness it needs is one a third-party
    // session cannot obtain.
    let trust = ah_config_types::session_trust::SessionTrustClass::for_session(
        ah_config_types::session_trust::ThirdPartyGrantPresence::Absent,
    );
    let witness = trust.trusted_local().expect("a trusted-local class yields the witness");
    let wanted = out.path().join("plaintext-control");
    assert!(!wanted.exists());
    let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, out.path()).expect("write ca again");
    let proxy = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path,
        ca_key_path,
        routes: std::iter::once((
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: "https://127.0.0.1:1".to_string(),
                custom_backend_base_url: None,
            },
        ))
        .collect(),
        upstream_ca_cert_path: None,
        enable_http2: false,
        capture_tx: None,
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: Some(
            ah_config_types::monitoring::PlaintextArtifactDir::for_trusted_local(
                witness,
                wanted.clone(),
            ),
        ),
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind with a resolved plaintext directory");
    assert!(
        wanted.is_dir(),
        "a bind WITH a resolved directory must create it, or the two assertions above \
         are about a proxy that never writes at all"
    );
    drop(proxy);
}

/// **The broker flags where there is no broker: refused, never ignored.**
///
/// This release has no provider credential broker, so `raw-tls-mitm-launch`
/// refuses `--credential-broker` and `--credential-broker-dir`
/// (`credential_broker_refused`). A launcher that ignored them would run a
/// trusted-local session with the provider credential in its own process while
/// the operator believed it was brokered.
///
/// Every refused invocation supplies `--route`, the last check before
/// `create_dir_all` + `generate_ca`, so the broker flag is the only thing that
/// stops it. The positive control drops just that flag and must write the CA certificate;
/// without it, the refusals are consistent with a launcher that refuses everything.
#[cfg(not(unix))]
#[test]
fn t_credential_broker_flags_are_refused_where_there_is_no_broker() {
    const ROUTE: [&str; 2] = ["--route", "api.test.local=https://127.0.0.1:1"];
    let handshake = tempfile::tempdir().expect("tempdir");
    let handshake_dir = handshake.path().to_string_lossy().into_owned();
    let cases: [(&str, &[&str]); 3] = [
        (
            "--credential-broker-dir",
            &["--credential-broker-dir", &handshake_dir],
        ),
        (
            "--credential-broker",
            &["--credential-broker", "127.0.0.1:1"],
        ),
        (
            "--credential-broker and --credential-broker-dir",
            &[
                "--credential-broker",
                "127.0.0.1:1",
                "--credential-broker-dir",
                &handshake_dir,
            ],
        ),
    ];
    for grant in [None, Some("1")] {
        for (named, flags) in cases {
            let d = tempfile::tempdir().expect("tempdir");
            let args: Vec<&str> = flags.iter().chain(ROUTE.iter()).copied().collect();
            let out = launch(d.path(), grant, &args);
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(
                !out.status.success(),
                "grant={grant:?} {named}: a broker flag on a platform without a broker must \
                 fail the launch; stderr={err}"
            );
            if grant.is_some() {
                // Under the grant this release refuses the launch first.
                assert!(
                    err.contains("third_party_launch_refused: third_party_native_minimal_v1"),
                    "grant={grant:?} {named}: the refusal must be the third-party one: {err}"
                );
            } else {
                assert!(
                    err.contains("credential_broker_refused"),
                    "grant={grant:?} {named}: the refusal must be the typed one: {err}"
                );
                assert!(
                    err.contains(named),
                    "grant={grant:?} {named}: the refusal must name what asked: {err}"
                );
            }
            assert!(
                entries(d.path()).is_empty(),
                "grant={grant:?} {named}: the refusal must precede every side effect; found {:?}",
                entries(d.path())
            );
        }
    }

    // THE POSITIVE CONTROL, ONE VARIABLE CHANGED: no broker flag.
    let d = tempfile::tempdir().expect("tempdir");
    let out = launch(d.path(), None, &ROUTE);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !err.contains("credential_broker_refused"),
        "a launch that names no broker must not be refused for one: {err}"
    );
    assert!(
        entries(d.path()).iter().any(|name| name == "ca.pem"),
        "the control must get far enough to write the CA certificate, or the refusals above prove \
         nothing; got {:?} stderr={err}",
        entries(d.path())
    );
}
