// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M23 residual 4** — the PCR-binding half of the Verification row
//! `t_the_pin_policy_and_device_seed_are_bound_to_a_measured_platform`:
//!
//! > against a software TPM, a pin policy sealed under one PCR set must NOT
//! > unseal under another — the only assertion that distinguishes a TPM-bound
//! > pin from a file.
//!
//! ## Why this file refuses instead of skipping
//!
//! The property under test is a **refusal**, and a refusal that is never
//! exercised is indistinguishable from an absent one — which is exactly the
//! state `crates/ah-vault/src/unlock/tpm.rs` was in before this file existed:
//! `unseal`'s doc comment promised *"if PCR-bound, a changed platform state
//! fails"* while `sealed_data_template` set no `auth_policy` at all and `unseal`
//! used a null-auth session. A test that skipped when no TPM was reachable
//! would have reported green over that for as long as it stood.
//!
//! So this file starts its **own** `swtpm` and panics, naming what is missing,
//! if `swtpm`, the `tpm2-tools` CLI or the TPM transport is unreachable. Two
//! tests in `ah-platform-api` take the same stance deliberately
//! (`m15_sso_pg::enterprise_oidc_callback_…` and
//! `team_integration::test_workspace_list_and_move_…_pg`, which `panic!` rather
//! than `return`) against 135 that skip; this follows those two.
//!
//! `nix/devshell.nix` already lists `pkgs.swtpm` and `pkgs.tpm2-tools` for this
//! purpose, so inside the repository dev shell the requirement holds and outside
//! it the refusal is the correct answer.
//!
//! ## Two environment claims, measured rather than inherited
//!
//! Measured on this host (swtpm 0.10.1, tpm2-tools 5.7, tpm2-tss 4.2.0) at the
//! time this file landed:
//!
//! - the TCTI the `tpm` feature can actually reach a software TPM through is
//!   **`swtpm:host=localhost,port=<port>`**, read from `TPM2TOOLS_TCTI` (or
//!   `TCTI`/`TEST_TCTI`) by `TctiNameConf::from_environment_variable`. That
//!   function does **not** read `TSS2_TCTI`, and `mssim:` speaks a different
//!   protocol;
//! - **no `LD_LIBRARY_PATH` adjustment is needed.** `tpm.rs`'s test doc comment
//!   claimed the tpm2-tss runtime library directory had to be prepended so
//!   `tctildr` could `dlopen libtss2-tcti-swtpm.so`; both `tpm2_pcrread` and the
//!   in-process `tss-esapi` path were measured working with `LD_LIBRARY_PATH`
//!   untouched, so this file sets nothing and the stale claim was removed from
//!   `tpm.rs`.
//!
//! ## Not in scope, and measured rather than assumed
//!
//! The row carries two further clauses, and neither is reachable from shipped
//! code. Both were measured at the revision this file landed on
//! (`7f8b779ba` / platform `4707ee0`) rather than inherited:
//!
//! - `StoreProvenance::OsKeystore` must report `deployment_rewritable: false`
//!   only where that holds. That type is `ah-native-root`'s, not this crate's,
//!   and has **no production constructor**: `StoreProvenance::OsKeystore {`
//!   occurs twice in the tree, at `crates/ah-native-root/src/policy.rs:653` and
//!   `:662`, both **after** that file's `#[cfg(test)]` at `:549`.
//!   `impl PinPolicyStore for` likewise has exactly two implementors,
//!   `ExternalFilePinStore` (`policy.rs:420`) and `FixturePinStore` (`:525`),
//!   neither TPM- nor keystore-backed.
//! - M23 residual 5 — a *different* binary in the same user session must be
//!   refused the device seed by the keystore's own error. The arm that would
//!   express it, `ClientRoot::OsBoundMeasuredClient`, carries its mechanism as a
//!   **string** and also has no production constructor: its three constructions
//!   are at `operator_private.rs:298` and `client_root.rs:165`, both inside
//!   those files' `#[cfg(test)]` modules (`:278` and `:149`), plus
//!   `tests/tpwi_m9_vault_prf_root.rs:859`. Nothing in `crates/ah-vault/`
//!   requests a code-identity ACL from a keystore: `unlock.rs:333`/`:340`
//!   install `apple_native_keyring_store::keychain::Store::new()` and
//!   `windows_native_keyring_store::Store::new()` with no `SecAccessControl` /
//!   `kSecAttrAccess` / code-requirement call anywhere, and the tree's only
//!   `SecRequirementCreateWithString` is `crates/ah-ipc/src/codesign.rs:130`,
//!   an IPC peer check rather than a keystore item ACL.
//!
//! The ledger row records both measurements and stays `pending` on both
//! clauses.

#![cfg(tpm_backend)]

use ah_process_output::ReliableOutput;
use std::env;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_vault::unlock::tpm::{SealedRuk, seal_to_pcrs, unseal};
use ah_vault::unlock::{PcrBank, PcrBinding, RootUnlockKey};
use tempfile::TempDir;

/// The PCR this test moves. **16 is the debug PCR**: `TPM2_PCR_Reset` is
/// permitted on it from locality 0, which is the only reason a test can put the
/// platform back into the state it sealed under and so run the one-variable
/// control in *both* directions. Production seals under
/// `PcrBinding::measured_boot` (`sha256:0,2,4,7`) precisely because 16 is
/// resettable — see that function's doc comment.
const TEST_PCR: u8 = 16;

/// Panic with the house "refusing a vacuous pass" wording.
///
/// Every environment failure in this file goes through here, so a reader of a red
/// run can tell a missing tool from a failed assertion at a glance.
fn refuse(what: &str) -> ! {
    panic!(
        "refusing a vacuous pass of the TPM PCR-binding proof: {what}. This test does \
         not skip — the property under test is a refusal, and a refusal that never runs \
         is indistinguishable from an absent one. Run it inside the repository dev shell \
         (`nix develop`), which provides swtpm and tpm2-tools."
    )
}

/// A `swtpm` instance owned by one test: its own state directory, its own TCP
/// ports, killed on drop.
struct SoftwareTpm {
    child: Child,
    port: u16,
    /// Kept alive so the TPM state directory outlives the simulator.
    _state: TempDir,
}

/// Claim a free loopback TCP port `p` such that `p + 1` is free too, and return
/// `p`.
///
/// The pair is not an optimisation: the `swtpm` TCTI derives the **control**
/// socket as `port + 1` from the single `port=` it is given
/// (`tcti-swtpm.c:tcti_control_command`), so two independently-chosen ephemeral
/// ports produce a simulator whose data channel answers and whose control
/// channel does not — which is `Could not set locality via control channel:
/// 0xa000a` and a TCTI that fails to initialise. Measured, not assumed: that is
/// exactly how this test failed on its first run.
fn free_port_pair() -> u16 {
    for _ in 0..64 {
        let first = match TcpListener::bind("127.0.0.1:0") {
            Ok(listener) => listener,
            Err(e) => refuse(&format!("cannot bind a loopback port ({e})")),
        };
        let port = match first.local_addr() {
            Ok(addr) => addr.port(),
            Err(e) => refuse(&format!("cannot read the bound port ({e})")),
        };
        if port == u16::MAX {
            continue;
        }
        if TcpListener::bind(("127.0.0.1", port + 1)).is_ok() {
            // Both listeners drop here, freeing the pair for swtpm.
            return port;
        }
    }
    refuse("could not find a free loopback port whose successor is also free in 64 tries")
}

impl SoftwareTpm {
    /// Start a software TPM, or refuse.
    ///
    /// Sets `TPM2TOOLS_TCTI` for this process so `ah_vault::unlock::tpm`'s own
    /// `tcti()` resolves to this instance. nextest runs each test in its own
    /// process, so this process-global variable belongs to this test alone.
    fn start() -> Self {
        match Command::new("swtpm")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => {}
            Ok(status) => refuse(&format!("`swtpm --version` exited {status}")),
            Err(e) if e.kind() == ErrorKind::NotFound => refuse("`swtpm` is not on PATH"),
            Err(e) => refuse(&format!("cannot run `swtpm` ({e})")),
        }

        let state = match TempDir::new() {
            Ok(dir) => dir,
            Err(e) => refuse(&format!("cannot create a TPM state directory ({e})")),
        };
        let port = free_port_pair();
        let ctrl = port + 1;
        let child = Command::new("swtpm")
            .arg("socket")
            .arg("--tpm2")
            .arg("--server")
            .arg(format!("type=tcp,port={port}"))
            .arg("--ctrl")
            .arg(format!("type=tcp,port={ctrl}"))
            .arg("--flags")
            .arg("not-need-init,startup-clear")
            .arg("--tpmstate")
            .arg(format!("dir={}", state.path().display()))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn();
        let child = match child {
            Ok(child) => child,
            Err(e) => refuse(&format!("cannot spawn `swtpm socket` ({e})")),
        };

        let tpm = Self {
            child,
            port,
            _state: state,
        };

        // Poll for BOTH channels rather than sleeping a fixed interval: a fixed
        // sleep is a flake on a host whose load average has been over 100, and
        // the control channel is the one whose absence the TCTI reports as a
        // locality failure rather than as a connection failure.
        for (label, p) in [("data", port), ("control", ctrl)] {
            let addr: SocketAddr = match format!("127.0.0.1:{p}").parse() {
                Ok(addr) => addr,
                Err(e) => refuse(&format!("cannot form the swtpm address ({e})")),
            };
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok() {
                    break;
                }
                if Instant::now() >= deadline {
                    refuse(&format!(
                        "swtpm did not accept a connection on its {label} channel \
                         127.0.0.1:{p} within 60s"
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        env::set_var("TPM2TOOLS_TCTI", tpm.tcti());
        tpm
    }

    /// The TCTI string for this instance. `swtpm:` and not `mssim:` — the two
    /// TCTIs speak different protocols and this simulator serves `swtpm`'s.
    fn tcti(&self) -> String {
        format!("swtpm:host=localhost,port={}", self.port)
    }

    /// Run a `tpm2_*` tool against this instance, returning its stdout and
    /// refusing on any non-zero exit.
    fn tpm2(&self, tool: &str, args: &[&str]) -> String {
        let output = Command::new(tool)
            .args(args)
            .env("TPM2TOOLS_TCTI", self.tcti())
            .reliable_output();
        let output = match output {
            Ok(output) => output,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                refuse(&format!("`{tool}` is not on PATH"))
            }
            Err(e) => refuse(&format!("cannot run `{tool}` ({e})")),
        };
        if !output.status.success() {
            refuse(&format!(
                "`{tool} {}` exited {} — stderr: {}",
                args.join(" "),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// The current value of `sha256:<index>`, as the hex digits `tpm2_pcrread`
    /// prints.
    ///
    /// Refuses rather than returning a default when the tool's output carries no
    /// line for the index, so a changed output format cannot read as "the PCR did
    /// not move".
    fn pcr_value(&self, index: u8) -> String {
        let out = self.tpm2("tpm2_pcrread", &[&format!("sha256:{index}")]);
        for line in out.lines() {
            let Some((label, value)) = line.trim().split_once(':') else {
                continue;
            };
            if label.trim() == index.to_string() {
                return value.trim().to_string();
            }
        }
        refuse(&format!(
            "tpm2_pcrread printed no `{index}:` line for sha256:{index} — output was {out:?}"
        ))
    }

    /// Extend `sha256:<index>` with a fixed non-zero digest: the ONE VARIABLE.
    fn pcr_extend(&self, index: u8) {
        let digest = "01".repeat(32);
        self.tpm2("tpm2_pcrextend", &[&format!("{index}:sha256={digest}")]);
    }

    /// Reset `sha256:<index>` to its post-`startup-clear` value, putting the one
    /// variable back.
    fn pcr_reset(&self, index: u8) {
        self.tpm2("tpm2_pcrreset", &[&index.to_string()]);
    }
}

impl Drop for SoftwareTpm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// t_the_pin_policy_and_device_seed_are_bound_to_a_measured_platform — a blob
/// sealed under one PCR set does not unseal under another, with the restore as
/// the one-variable control.
///
/// Six steps. Step 5 is what keeps step 3 from being satisfied by a seal that
/// never unseals at all, and step 6 is what keeps the *recorded* selection from
/// being decoration:
///
/// 1. seal under `sha256:16` at platform state **A**, and require the blob to
///    record that selection;
/// 2. unseal at **A** — the positive control that the scheme works;
/// 3. extend PCR 16 (the one variable) to state **B**, and require the *same*
///    blob to be refused by the TPM's own policy check;
/// 4. reset PCR 16 back to **A**, asserted by re-reading the register;
/// 5. unseal the same blob again and recover the same 32 bytes;
/// 6. replay the same blob against a *different* selection at state **A** and
///    require that to be refused too;
/// 7. and require the EMPTY selection to be refused on both the seal and the
///    unseal path, because `PcrBinding`'s fields are `pub` and its
///    `Deserialize` has no validating hook, so `PcrBinding::new`'s refusal is
///    not reachable-only — a struct literal in another crate and a
///    `{"bank":"sha256","pcrs":[]}` blob both produce one, and a policy over
///    the empty selection is reproduced by every platform state.
#[test]
fn t_the_pin_policy_and_device_seed_are_bound_to_a_measured_platform() {
    let tpm = SoftwareTpm::start();
    let binding = PcrBinding::new(PcrBank::Sha256, &[TEST_PCR])
        .expect("sha256:16 is a valid one-PCR selection");

    let state_a = tpm.pcr_value(TEST_PCR);

    // 1 — seal at state A.
    let ruk = RootUnlockKey::generate();
    let sealed = seal_to_pcrs(&ruk, &binding).unwrap_or_else(|e| {
        panic!(
            "sealing under {} at state A must succeed: {e}",
            binding.describe()
        )
    });
    assert_eq!(
        sealed.pcrs, binding,
        "the sealed blob must RECORD the PCR set it was bound to, or nothing can replay \
         the policy that unseals it"
    );
    assert!(
        !sealed.public.is_empty() && !sealed.private.is_empty(),
        "a sealed blob carries both marshalled areas"
    );

    // 2 — the positive control: it unseals at the state it was sealed under.
    let at_a = unseal(&sealed)
        .unwrap_or_else(|e| panic!("the blob must unseal at the state it was sealed under: {e}"));
    assert_eq!(
        at_a.as_bytes(),
        ruk.as_bytes(),
        "unsealing at state A returns the sealed RUK"
    );

    // 3 — THE ONE VARIABLE: move PCR 16 and change nothing else.
    tpm.pcr_extend(TEST_PCR);
    let state_b = tpm.pcr_value(TEST_PCR);
    assert_ne!(
        state_a, state_b,
        "the one variable must actually have moved, or the refusal below proves nothing"
    );

    let refusal = unseal(&sealed)
        .expect_err(
            "a pin policy sealed under one PCR set must NOT unseal under another — this is \
             the only assertion that distinguishes a TPM-bound pin from a file",
        )
        .to_string();
    assert!(
        refusal.contains("policy check failed") || refusal.contains("0x99d"),
        "the refusal must come from the TPM's own policy check rather than from a \
         caller-side comparison; got: {refusal}"
    );

    // 4 — put the one variable back.
    tpm.pcr_reset(TEST_PCR);
    assert_eq!(
        tpm.pcr_value(TEST_PCR),
        state_a,
        "resetting PCR 16 must restore state A exactly, or step 5 is not a control"
    );

    // 5 — and the SAME blob unseals again. Without this, a seal that never
    //     unseals at all would satisfy step 3.
    let at_a_again = unseal(&sealed).unwrap_or_else(|e| {
        panic!("the same blob must unseal again once state A is restored: {e}")
    });
    assert_eq!(
        at_a_again.as_bytes(),
        ruk.as_bytes(),
        "the restored state recovers the same RUK, so the refusal in step 3 was about the \
         PCR value and not about the blob"
    );

    // 6 — the RECORDED selection is load-bearing. The same public/private areas
    //     with a different selection are refused at the unchanged platform
    //     state: an implementation that ignored `SealedRuk::pcrs` and replayed a
    //     hard-coded selection would pass steps 1-5 and fail here.
    let widened = PcrBinding::new(PcrBank::Sha256, &[TEST_PCR, TEST_PCR + 1])
        .expect("sha256:16,17 is a valid selection");
    let mislabelled = SealedRuk {
        public: sealed.public.clone(),
        private: sealed.private.clone(),
        pcrs: widened,
    };
    let wrong_selection = unseal(&mislabelled)
        .expect_err("a blob replayed against a DIFFERENT PCR selection must be refused")
        .to_string();
    assert!(
        wrong_selection.contains("policy check failed") || wrong_selection.contains("0x99d"),
        "replaying the wrong selection must fail the TPM's policy check; got: \
         {wrong_selection}"
    );

    // 7 — the EMPTY selection is refused on BOTH paths, by the point of use and
    //     not only by `PcrBinding::new`. Built by struct literal, which is what
    //     an external caller and `serde` can both produce past the constructor.
    let nothing = PcrBinding {
        bank: PcrBank::Sha256,
        pcrs: Vec::new(),
    };
    let sealed_nothing = seal_to_pcrs(&RootUnlockKey::generate(), &nothing)
        .expect_err("sealing under the EMPTY selection must be refused")
        .to_string();
    assert!(
        sealed_nothing.contains("at least one PCR"),
        "the seal-path refusal must name what is missing; got: {sealed_nothing}"
    );
    let unsealed_nothing = unseal(&SealedRuk {
        public: sealed.public.clone(),
        private: sealed.private.clone(),
        pcrs: nothing,
    })
    .expect_err("unsealing against the EMPTY selection must be refused")
    .to_string();
    assert!(
        unsealed_nothing.contains("at least one PCR"),
        "the unseal-path refusal must name what is missing; got: {unsealed_nothing}"
    );
}

/// t_the_pin_policy_and_device_seed_are_bound_to_a_measured_platform — the
/// structural half: the sealed object admits **no** password path, so the policy
/// is the only way to satisfy it.
///
/// Without this, the PCR refusal above could hold while the blob *also* unsealed
/// under an empty password. `TPM2_Unseal` needs USER-role authorization, and with
/// `userWithAuth` SET the TPM accepts *either* the object's `authValue` — empty
/// here — *or* the policy. That is the state the template was in before this
/// change (`user_with_auth(true)` and no `auth_policy`), and it is why the ledger
/// row called the binding a claim with no implementation under it.
///
/// Asserted over the marshalled `TPMT_PUBLIC` the TPM returned, whose layout is
/// fixed by TPM 2.0 Part 2 §12.2.4: `type` (2) ‖ `nameAlg` (2) ‖
/// `objectAttributes` (4) ‖ `authPolicy` as a `TPM2B` (2 + n). The two
/// fixed-value fields are checked FIRST, so a marshalling change moves the
/// offsets into a loud failure rather than into a silently-wrong attribute read.
#[test]
fn t_the_pin_policy_and_device_seed_are_bound_to_a_measured_platform_admits_no_password_path() {
    const TPM_ALG_KEYEDHASH: u16 = 0x0008;
    const TPM_ALG_SHA256: u16 = 0x000B;
    // `objectAttributes` bits, TPM 2.0 Part 2 Table 31.
    const FIXED_TPM: u32 = 1 << 1;
    const FIXED_PARENT: u32 = 1 << 4;
    const USER_WITH_AUTH: u32 = 1 << 6;

    let _tpm = SoftwareTpm::start();
    let binding = PcrBinding::new(PcrBank::Sha256, &[TEST_PCR]).expect("a valid selection");
    let sealed = seal_to_pcrs(&RootUnlockKey::generate(), &binding)
        .unwrap_or_else(|e| panic!("sealing must succeed: {e}"));

    let public = &sealed.public;
    assert!(
        public.len() >= 42,
        "a marshalled TPMT_PUBLIC with a 32-byte authPolicy is at least 42 bytes; got {}",
        public.len()
    );

    // Calibrate the offsets before trusting them.
    let alg_type = u16::from_be_bytes([public[0], public[1]]);
    let name_alg = u16::from_be_bytes([public[2], public[3]]);
    assert_eq!(
        alg_type, TPM_ALG_KEYEDHASH,
        "offset 0 must be TPM_ALG_KEYEDHASH ({TPM_ALG_KEYEDHASH:#06x}) — if it is not, this \
         test is reading the wrong bytes and every assertion below it is void"
    );
    assert_eq!(
        name_alg, TPM_ALG_SHA256,
        "offset 2 must be TPM_ALG_SHA256 ({TPM_ALG_SHA256:#06x}) — same calibration"
    );

    let attributes = u32::from_be_bytes([public[4], public[5], public[6], public[7]]);
    let policy_len = u16::from_be_bytes([public[8], public[9]]);

    assert_eq!(
        attributes & USER_WITH_AUTH,
        0,
        "userWithAuth must be CLEAR: with it SET the sealed RUK also unseals under the \
         object's (empty) authValue, so the PCR policy would be one of two accepted paths \
         rather than the only one. objectAttributes = {attributes:#010x}"
    );
    assert_eq!(
        policy_len, 32,
        "authPolicy must be a 32-byte SHA-256 policy digest; a zero-length authPolicy is a \
         blob bound to the TPM and to no platform state at all"
    );
    assert_ne!(
        &public[10..42],
        &[0u8; 32][..],
        "the policy digest must not be all zeros"
    );
    assert_eq!(
        attributes & (FIXED_TPM | FIXED_PARENT),
        FIXED_TPM | FIXED_PARENT,
        "fixedTPM and fixedParent must stay SET, so the blob remains useless off-host. \
         objectAttributes = {attributes:#010x}"
    );
}
