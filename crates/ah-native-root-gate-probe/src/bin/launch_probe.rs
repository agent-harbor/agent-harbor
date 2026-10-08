// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore nixbase

#![allow(clippy::disallowed_methods)]
// same: the launch probe reports the vault's answer on stdout and the test asserts on those exact keys

//! The **measured-launch probe** (TPWI **M24**, closing **M23 residual 1**).
//!
//! # Why a binary and not a test
//!
//! M23's residual 1, in its own words: the native gate's presence on the launch
//! path rests on a compiled call site, and *"the success branch needs the
//! **running** binary to be the pinned artifact, and a cargo test binary under
//! the build directory is not — so 'a measured native launch declares a
//! non-replaceable post-unlock root and the vault unlocks under it' is never
//! driven end to end."*
//!
//! A test cannot be the pinned artifact. A binary that has been put **into the
//! Nix store** can: `measure_running_binary` resolves `/proc/self/exe`, which
//! the kernel answers from the mapping it made, so a process launched from
//! `/nix/store/<hash>-…` measures as that hash and nothing the program says can
//! change it. This file is that binary.
//!
//! # What it prints, and why it prints the VAULT's answer
//!
//! The residual's test says the assertion must come *"from the VAULT's side
//! rather than the launcher's, because the launcher already believes it declared
//! one"*. So the probe does the production thing —
//! [`ah_native_root::launch::native_client_root`], then
//! `Vault::with_post_unlock_root` — and then reads the root back **out of the
//! vault** after the unlock gate has run, printing what the vault holds. The
//! launcher's own return value is printed separately and under a different key,
//! so a test can see the two and assert on the vault's.
//!
//! # The credential artifact is produced, so its absence is countable
//!
//! A verdict alone cannot distinguish "refused before releasing credential
//! material" from "released it, then refused". So on the success path — and only
//! there, strictly after the vault reports an unlocked session under a declared
//! root — the probe writes `credential-released` into the credentials directory.
//! A fail-closed launch leaves no such file, and the test counts the file rather
//! than reading the exit code.
//!
//! # Exit codes
//!
//! | code | meaning |
//! |---|---|
//! | 0 | the gate cleared, the vault unlocked under a declared root, the artifact was written |
//! | 2 | usage |
//! | 3 | no policy installed — the honest unconfigured case, which withholds the claim |
//! | 4 | the gate cleared and the vault refused the root |
//! | 5 | the gate refused: the running binary is not the pinned artifact |
//! | 6 | the vault unlocked but reported no declared root, or the wrong arm |

use std::io::Write;

use ah_vault::unlock::client_root::ClientRoot;
use ah_vault::vault::Vault;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: launch_probe <credentials-dir> <passphrase>");
        std::process::exit(2);
    }
    let credentials_dir = std::path::PathBuf::from(&args[1]);
    let passphrase = &args[2];

    // Printed for the audit trail and so a test can see that the probe really
    // is where it thinks it is. NOT the thing anything is asserted on: the
    // measurement below comes from the OS.
    match std::env::current_exe() {
        Ok(exe) => println!("EXE={}", exe.display()),
        Err(error) => println!("EXE_UNKNOWN={error}"),
    }

    // THE PRODUCTION CALL. Exactly what `ah agent start`'s
    // `inject_launch_credentials` calls, with no parameter through which this
    // program could supply a hash.
    let declared = match ah_native_root::launch::native_client_root() {
        Ok(Some(root)) => root,
        Ok(None) => {
            println!("GATE=unconfigured");
            std::process::exit(3);
        }
        Err(refusal) => {
            // The fail-closed path. Nothing has been written.
            println!("GATE_REFUSED={refusal}");
            std::process::exit(5);
        }
    };
    // The LAUNCHER's belief, printed under its own key so it cannot be mistaken
    // for the vault's answer.
    match &declared {
        ClientRoot::PinnedNativeVerifier { measurement } => {
            println!("LAUNCHER_BELIEVES={measurement}");
        }
        other => println!("LAUNCHER_BELIEVES_OTHER={other:?}"),
    }

    let mut vault = Vault::open(&credentials_dir).with_post_unlock_root(declared);
    if let Err(error) = vault.create(passphrase) {
        println!("VAULT_REFUSED={error}");
        std::process::exit(4);
    }

    // THE VAULT'S SIDE. Read back out of the vault after `store_unlocked`
    // applied the deliverable-5 gate.
    let Some(root) = vault.post_unlock_root() else {
        println!("VAULT_ROOT=none");
        std::process::exit(6);
    };
    match root {
        ClientRoot::PinnedNativeVerifier { measurement } => {
            println!("VAULT_ROOT=PinnedNativeVerifier");
            println!("VAULT_MEASUREMENT={measurement}");
        }
        other => {
            println!("VAULT_ROOT_OTHER={other:?}");
            std::process::exit(6);
        }
    }
    println!("VAULT_UNLOCKED={}", vault.is_unlocked());
    if !vault.is_unlocked() {
        std::process::exit(6);
    }

    // The countable artefact, written strictly after everything above.
    let artifact = credentials_dir.join("credential-released");
    let mut file = match std::fs::File::create(&artifact) {
        Ok(file) => file,
        Err(error) => {
            println!("ARTIFACT_FAILED={error}");
            std::process::exit(6);
        }
    };
    let _ = writeln!(
        file,
        "{}",
        match vault.post_unlock_root() {
            Some(ClientRoot::PinnedNativeVerifier { measurement }) => measurement.clone(),
            other => format!("{other:?}"),
        }
    );
    println!("ARTIFACT={}", artifact.display());
}
