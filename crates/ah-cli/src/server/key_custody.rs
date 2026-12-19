// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server key-custody`: the key-custody broker, the `ExecStart` of the
//! NixOS module's `ah-key-custody.service` (`nix/nixos-modules/ah-key-custody.nix`).
//!
//! It serves one user's pinned Agent Harbor processes on a Unix socket
//! (`ah_key_custody::linux::Broker`). With `--decision-keys` it also holds
//! approval front-ends' decision keys in the TPM and signs a decision only
//! after polkit has authenticated the person for
//! `dev.agentharbor.approvals.decide`, with the front-end's process as the
//! subject (`specs/Interactive-Login-Requests.md` APR-AREQ13 to APR-AREQ15).
//!
//! The processes it serves are this `ah` executable, by its `/nix/store`
//! path: the front-ends that reach the broker are `ah approvals` of the same
//! package.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Args;

/// `ah server key-custody`.
#[derive(Debug, Clone, Args)]
pub struct KeyCustodyArgs {
    /// The broker's state directory: its read key and, with
    /// `--decision-keys`, the decision keys' files
    #[arg(long)]
    pub state_dir: PathBuf,
    /// The Unix socket to serve on (it must not exist)
    #[arg(long)]
    pub socket: PathBuf,
    /// The socket's mode, octal
    #[arg(long, default_value = "0600")]
    pub socket_mode: String,
    /// The user whose processes are served (default: this process's user)
    #[arg(long)]
    pub served_user: Option<String>,
    /// Hold approval front-ends' decision keys in the TPM (APR-AREQ14)
    #[arg(long)]
    pub decision_keys: bool,
}

impl KeyCustodyArgs {
    /// Run the broker until it is stopped.
    pub async fn run(self) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            linux::run(self).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = self;
            bail!(
                "ah server key-custody runs on Linux only; macOS and Windows hold keys in their own stores"
            )
        }
    }
}

/// The socket mode, from its octal spelling.
pub fn parse_mode(text: &str) -> Result<u32> {
    let mode = u32::from_str_radix(text.trim_start_matches("0o"), 8)
        .with_context(|| format!("the socket mode {text} is not octal"))?;
    if mode > 0o777 {
        bail!("the socket mode {text} has bits beyond 0777");
    }
    Ok(mode)
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use ah_key_custody::decision::{DECIDE_ACTION_ID, DecisionService, PersonCheck};
    use ah_key_custody::linux::daemon::{load_or_create_read_key, process_start_time, uid_of};
    use ah_key_custody::linux::{Broker, PeerPolicy, PinnedExecutables};
    use ah_key_custody::{Refusal, RefusalCode};
    use ah_user_presence::PresenceOutcome;
    use ah_user_presence::polkit::PolkitPresence;

    /// polkit, asked about the front-end process with the decide action.
    struct PolkitDecisions {
        polkit: PolkitPresence,
        uid: u32,
        runtime: tokio::runtime::Handle,
    }

    impl PersonCheck for PolkitDecisions {
        fn confirm(&self, pid: i32, _prompt: &str) -> Result<(), Refusal> {
            let start_time = process_start_time(pid).map_err(|error| {
                Refusal::new(
                    RefusalCode::PeerExited,
                    format!("cannot read process {pid}'s start time: {error}"),
                )
            })?;
            let pid = u32::try_from(pid)
                .map_err(|_| Refusal::new(RefusalCode::InspectionFailed, "a negative pid"))?;
            match self.runtime.block_on(self.polkit.confirm_process(pid, start_time, self.uid)) {
                Ok(PresenceOutcome::Confirmed) => Ok(()),
                Ok(PresenceOutcome::Declined(why)) => {
                    Err(Refusal::new(RefusalCode::NotConfirmed, why))
                }
                Err(error) => Err(Refusal::new(RefusalCode::NoPolkitAgent, error.to_string())),
            }
        }
    }

    #[cfg(feature = "key-custody-tpm")]
    fn decision_tpm() -> Result<Box<dyn ah_key_custody::decision::DecisionTpm>> {
        let tpm = ah_key_custody::linux::tpm_decision::TpmDecisionKeys::open()
            .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
        Ok(Box::new(tpm))
    }

    #[cfg(not(feature = "key-custody-tpm"))]
    fn decision_tpm() -> Result<Box<dyn ah_key_custody::decision::DecisionTpm>> {
        bail!(
            "this ah was built without TPM support (the ah-cli feature key-custody-tpm), so it \
             cannot hold decision keys"
        )
    }

    pub(super) async fn run(args: KeyCustodyArgs) -> Result<()> {
        let served_uid = match &args.served_user {
            Some(name) => uid_of(name).with_context(|| format!("the served user {name}"))?,
            // SAFETY: geteuid cannot fail.
            None => unsafe { libc::geteuid() },
        };
        let key = load_or_create_read_key(&args.state_dir.join("read.key"))
            .context("the broker's read key")?;
        let own = std::env::current_exe()
            .and_then(|exe| exe.canonicalize())
            .context("this executable's path")?;
        let policy = PeerPolicy {
            served_uid,
            pinned: PinnedExecutables::new(std::slice::from_ref(&own), 0)
                .map_err(|error| anyhow::anyhow!("pin {}: {error}", own.display()))?,
            trusted_owner_uid: 0,
            min_ptrace_scope: 1,
        };
        let mut broker = Broker::bind(&args.socket, parse_mode(&args.socket_mode)?, policy, key)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        if args.decision_keys {
            let person = PolkitDecisions {
                polkit: PolkitPresence::with_action(DECIDE_ACTION_ID),
                uid: served_uid,
                runtime: tokio::runtime::Handle::current(),
            };
            let decisions = DecisionService::new(
                &args.state_dir.join("decision-keys"),
                decision_tpm()?,
                Box::new(person),
            )
            .context("the decision keys' directory")?;
            broker = broker.with_decisions(decisions);
        }
        tracing::info!(
            socket = %args.socket.display(),
            served_uid,
            decision_keys = args.decision_keys,
            "the key-custody broker is serving"
        );
        // The broker serves on this blocking thread; polkit's checks run on
        // the runtime this command was started on.
        tokio::task::spawn_blocking(move || {
            broker.serve_forever();
        })
        .await
        .context("the broker's thread")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The socket mode is octal, with or without `0o`, and at most 0777.
    #[test]
    fn the_socket_mode_is_octal() {
        assert_eq!(parse_mode("0600").expect("0600"), 0o600);
        assert_eq!(parse_mode("0o660").expect("0o660"), 0o660);
        assert!(parse_mode("0800").is_err());
        assert!(parse_mode("17777").is_err());
    }
}
