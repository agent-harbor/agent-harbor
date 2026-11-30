// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The first-start init of `ah server start` (`specs/CLI/server.md` §
//! "OPTIONS (REST TLS and first-start init)", milestone M7).
//!
//! A hub started from the container image has no first-boot unit and no
//! shell: the process itself prepares what the appliance's
//! `ah-hub-first-boot.service` does. When `AH_HUB_STATE_DIR` names a state
//! directory and the hub has not been claimed, [`run`] (before the listener
//! opens)
//!
//! 1. creates the internal CA and the server certificate in the
//!    `--rest-tls-dir` directory when it holds none, for `127.0.0.1`,
//!    `localhost` and the names in `AH_TLS_SANS`, and
//! 2. runs the `bootstrap-token --init` step in process, pinning the token to
//!    `<dir>/root-ca.crt` when that file exists.
//!
//! The step is idempotent, so on the appliance (whose unit already ran it) and
//! on every restart it changes nothing, and a failure is an error that stops
//! the start: the hub must never listen unclaimed without a token pending.

use std::net::IpAddr;
use std::path::Path;

use ah_rest_server::bootstrap_token::{
    BootstrapState, ClaimStatus, DEFAULT_RUNTIME_DIR, RUNTIME_DIR_ENV, STATE_DIR_ENV,
};
use ah_rest_server::tls_internal::{
    ROOT_CA_CERT_FILE, ROOT_CA_KEY_FILE, SERVER_CHAIN_FILE, SERVER_KEY_FILE, ensure_internal_tls,
};
use anyhow::{Context as _, Result, bail};

use super::bootstrap_token::{BootstrapTokenArgs, Outcome};

/// The environment variable naming the extra names and addresses of the
/// generated server certificate (comma or white-space separated), as the
/// appliance's launcher key `tls_sans` does.
pub const SANS_ENV: &str = "AH_TLS_SANS";

/// What [`run`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum FirstStart {
    /// `AH_HUB_STATE_DIR` is not set: this is not a bootstrap-token hub.
    NotAHub,
    /// The hub is claimed; nothing was touched.
    Claimed,
    /// The init ran (a no-op when a token was already pending).
    Initialised {
        /// A certificate directory was created.
        certificates_created: bool,
        /// The result of the `--init` step.
        outcome: Outcome,
    },
}

/// Run the first-start init from the process environment.
pub fn run_from_env(tls_dir: Option<&Path>, rest_host: IpAddr) -> Result<FirstStart> {
    let nonempty = |name: &str| {
        ah_proc_contain::server_secrets::var(name).ok().filter(|v| !v.trim().is_empty())
    };
    let Some(state_dir) = nonempty(STATE_DIR_ENV) else {
        return Ok(FirstStart::NotAHub);
    };
    let runtime_dir = nonempty(RUNTIME_DIR_ENV).unwrap_or_else(|| DEFAULT_RUNTIME_DIR.into());
    let sans = std::env::var(SANS_ENV).unwrap_or_default();
    run(
        Path::new(&state_dir),
        Path::new(&runtime_dir),
        tls_dir,
        &sans,
        rest_host,
    )
}

/// Run the first-start init for the given directories. `sans` is the value of
/// `AH_TLS_SANS`.
pub fn run(
    state_dir: &Path,
    runtime_dir: &Path,
    tls_dir: Option<&Path>,
    sans: &str,
    rest_host: IpAddr,
) -> Result<FirstStart> {
    let state = BootstrapState::open(state_dir, runtime_dir)
        .map_err(anyhow::Error::new)
        .context("opening the hub bootstrap state for the first-start init")?;
    if state.status() == ClaimStatus::Redeemed {
        return Ok(FirstStart::Claimed);
    }

    let mut certificates_created = false;
    if let Some(dir) = tls_dir {
        let chain = dir.join(SERVER_CHAIN_FILE).exists();
        let key = dir.join(SERVER_KEY_FILE).exists();
        // Our own directory (it holds the root CA's key) that a first start
        // was killed in the middle of is finished; a directory with only one
        // of the operator's two files is not ours to complete, and the start
        // is refused with the missing file named.
        let ours = dir.join(ROOT_CA_KEY_FILE).exists();
        if (!chain && !key) || (ours && !(chain && key)) {
            let extra: Vec<String> = sans
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|san| !san.is_empty())
                .map(str::to_string)
                .collect();
            if extra.is_empty() && !rest_host.is_loopback() {
                bail!(
                    "{SANS_ENV} is empty: the hub listens on {rest_host} and has no certificate in \
                     {}, so it cannot issue one for the address or name clients will use; set \
                     {SANS_ENV} (comma separated) or mount a certificate",
                    dir.display()
                );
            }
            let mut names = vec!["127.0.0.1".to_string(), "localhost".to_string()];
            names.extend(extra);
            ensure_internal_tls(dir, &names)
                .with_context(|| format!("creating the internal CA in {}", dir.display()))?;
            certificates_created = true;
        }
    }

    // A mounted certificate without a root leaves the token unpinned: the
    // client then trusts its own store.
    let root = tls_dir.map(|dir| dir.join(ROOT_CA_CERT_FILE)).filter(|root| root.is_file());
    let args = BootstrapTokenArgs {
        init: true,
        state_dir: state_dir.to_path_buf(),
        runtime_dir: runtime_dir.to_path_buf(),
        tls_ca_fingerprint: None,
        tls_ca_cert_file: root,
    };
    let outcome = args.execute().context("first-start init (bootstrap-token --init)")?;
    Ok(FirstStart::Initialised {
        certificates_created,
        outcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOPBACK: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    #[test]
    fn creates_certificates_and_a_pinned_token_then_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (state, runtime, tls) = (
            tmp.path().join("state"),
            tmp.path().join("run"),
            tmp.path().join("tls"),
        );
        let first = run(&state, &runtime, Some(&tls), "", LOOPBACK).unwrap();
        assert!(matches!(
            first,
            FirstStart::Initialised {
                certificates_created: true,
                outcome: Outcome::Initialised {
                    identity_generated: true
                }
            }
        ));
        let token = std::fs::read_to_string(runtime.join("initial-token")).unwrap();
        let fingerprint =
            ah_rest_server::tls_internal::root_fingerprint_of_file(&tls.join(ROOT_CA_CERT_FILE))
                .unwrap();
        assert!(token.trim().ends_with(&format!("_fp_{fingerprint}")));

        let second = run(&state, &runtime, Some(&tls), "", LOOPBACK).unwrap();
        assert_eq!(
            second,
            FirstStart::Initialised {
                certificates_created: false,
                outcome: Outcome::AlreadyPending
            }
        );
        assert_eq!(
            token,
            std::fs::read_to_string(runtime.join("initial-token")).unwrap()
        );
    }

    #[test]
    fn a_mounted_certificate_without_a_root_gives_an_unpinned_token() {
        let tmp = tempfile::tempdir().unwrap();
        let tls = tmp.path().join("tls");
        ensure_internal_tls(&tls, &["localhost".to_string()]).unwrap();
        std::fs::remove_file(tls.join(ROOT_CA_CERT_FILE)).unwrap();
        run(
            &tmp.path().join("state"),
            &tmp.path().join("run"),
            Some(&tls),
            "",
            LOOPBACK,
        )
        .unwrap();
        let token = std::fs::read_to_string(tmp.path().join("run/initial-token")).unwrap();
        assert!(!token.contains("_fp_"), "{token}");
    }

    #[test]
    fn extra_names_reach_the_certificate_and_an_empty_list_off_loopback_refuses() {
        let tmp = tempfile::tempdir().unwrap();
        let wide: IpAddr = "0.0.0.0".parse().unwrap();
        let refused = run(
            &tmp.path().join("state"),
            &tmp.path().join("run"),
            Some(&tmp.path().join("tls")),
            " ,",
            wide,
        )
        .unwrap_err();
        assert!(format!("{refused:#}").contains(SANS_ENV), "{refused:#}");
        assert!(
            !tmp.path().join("tls").exists(),
            "a refused start creates nothing"
        );
        assert!(!tmp.path().join("run/initial-token").exists());

        run(
            &tmp.path().join("state"),
            &tmp.path().join("run"),
            Some(&tmp.path().join("tls")),
            "203.0.113.9, hub.example.com",
            wide,
        )
        .unwrap();
        let sans = std::fs::read_to_string(tmp.path().join("tls/server.sans")).unwrap();
        for name in ["127.0.0.1", "localhost", "203.0.113.9", "hub.example.com"] {
            assert!(sans.contains(name), "{name} in {sans}");
        }
    }

    #[test]
    fn a_claimed_hub_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(state.join("bootstrap")).unwrap();
        std::fs::write(state.join("bootstrap/redeemed.marker"), b"").unwrap();
        let tls = tmp.path().join("tls");
        assert_eq!(
            run(&state, &tmp.path().join("run"), Some(&tls), "", LOOPBACK).unwrap(),
            FirstStart::Claimed
        );
        assert!(!tls.exists() && !tmp.path().join("run").exists());
    }

    #[test]
    fn a_failing_step_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("state-is-a-file");
        std::fs::write(&file, b"x").unwrap();
        assert!(run(&file, &tmp.path().join("run"), None, "", LOOPBACK).is_err());
    }

    #[test]
    fn a_lost_plaintext_is_minted_again_with_the_same_pin_and_certificates() {
        let tmp = tempfile::tempdir().unwrap();
        let (state, runtime, tls) = (
            tmp.path().join("state"),
            tmp.path().join("run"),
            tmp.path().join("tls"),
        );
        run(&state, &runtime, Some(&tls), "", LOOPBACK).unwrap();
        let first = std::fs::read_to_string(runtime.join("initial-token")).unwrap();
        let root = std::fs::read(tls.join(ROOT_CA_CERT_FILE)).unwrap();
        // The runtime directory is tmpfs: a container restart empties it.
        std::fs::remove_file(runtime.join("initial-token")).unwrap();
        let again = run(&state, &runtime, Some(&tls), "", LOOPBACK).unwrap();
        assert!(matches!(
            again,
            FirstStart::Initialised {
                certificates_created: false,
                outcome: Outcome::Initialised {
                    identity_generated: false
                }
            }
        ));
        let second = std::fs::read_to_string(runtime.join("initial-token")).unwrap();
        assert_ne!(
            first, second,
            "the old token cannot be recovered, a new one is minted"
        );
        let pin = |token: &str| token.trim().rsplit("_fp_").next().map(str::to_string);
        assert_eq!(pin(&first), pin(&second), "the same root is pinned");
        assert_eq!(root, std::fs::read(tls.join(ROOT_CA_CERT_FILE)).unwrap());
    }

    #[test]
    fn an_interrupted_internal_ca_directory_is_finished_but_a_foreign_one_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        let ours = tmp.path().join("ours");
        ensure_internal_tls(&ours, &["localhost".to_string()]).unwrap();
        std::fs::remove_file(ours.join(SERVER_CHAIN_FILE)).unwrap();
        let outcome = run(
            &tmp.path().join("s1"),
            &tmp.path().join("r1"),
            Some(&ours),
            "",
            LOOPBACK,
        )
        .unwrap();
        assert!(matches!(
            outcome,
            FirstStart::Initialised {
                certificates_created: true,
                ..
            }
        ));
        assert!(ours.join(SERVER_CHAIN_FILE).is_file());

        // Only the operator's key: not completed, not overwritten.
        let theirs = tmp.path().join("theirs");
        std::fs::create_dir_all(&theirs).unwrap();
        std::fs::write(theirs.join(SERVER_KEY_FILE), b"their key").unwrap();
        run(
            &tmp.path().join("s2"),
            &tmp.path().join("r2"),
            Some(&theirs),
            "",
            LOOPBACK,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(theirs.join(SERVER_KEY_FILE)).unwrap(),
            b"their key"
        );
        assert!(!theirs.join(SERVER_CHAIN_FILE).exists());
    }
}
