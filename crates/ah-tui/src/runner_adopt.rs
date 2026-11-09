// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent record --adopt <hand-off file>`: a runner that takes over a
//! session from the runner before it (`specs/Live-Upgrades.md` § Stop and
//! resume, steps 4 and 5).
//!
//! The hand-off file ([`ah_agents::runner_handoff::Handoff`]) carries what the
//! old runner provisioned and owns. Adopting it means this runner provisions
//! none of that again: it starts in the workspace, runs the resume command
//! with the launch environment, binds the session socket the old runner
//! released, appends to the `.ahr` as the next generation, and writes its own
//! manifest as `{session}.{generation}.json`.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Args;

use ah_agents::runner_handoff::{AdoptedResources, Handoff};

use crate::record::RecordArgs;

/// The `--adopt` argument and what adopting it settled.
#[derive(Args, Debug, Clone, Default)]
pub struct AdoptArgs {
    /// The hand-off file of the runner this one replaces. The command, its
    /// environment, the session, its socket and recording, and the terminal
    /// size all come from it, so none of them may be given as well. Hidden:
    /// plumbing between the old runner and the new one.
    #[arg(id = "adopt", long = "adopt", value_name = "FILE", hide = true)]
    pub file: Option<PathBuf>,

    /// What adopting settled, once [`apply`] has read the file.
    #[arg(skip)]
    pub adopted: Option<Adopted>,
}

/// What a hand-off file settled for this runner.
#[derive(Debug, Clone)]
pub struct Adopted {
    /// This runner's generation.
    pub runner_generation: u64,
    /// The old runner's manifest.
    pub predecessor_manifest: PathBuf,
    /// What the session's launch provisioned, which this runner did not.
    pub resources: AdoptedResources,
    /// The frame sequence the old runner's final manifest ended at: the next
    /// generation's frames continue from it.
    pub last_emitted_frame_seq: Option<u64>,
    /// The file that claims this generation of the session for this runner,
    /// removed when it exits.
    pub claim: PathBuf,
}

/// Settle `args` from the hand-off file `--adopt` names, if it names one:
/// read and check it, then replace the arguments a launch would have given
/// with the ones it records. Idempotent, as the settling that follows it is.
pub fn apply(args: &mut RecordArgs) -> Result<()> {
    let Some(file) = args.adoption.file.clone() else {
        if args.command.is_empty() {
            bail!("a command is required unless --adopt names a hand-off file");
        }
        return Ok(());
    };
    if args.adoption.adopted.is_some() {
        return Ok(());
    }
    if !args.command.is_empty()
        || !args.args.is_empty()
        || args.session_id.is_some()
        || args.session_socket.is_some()
        || args.out_file.is_some()
    {
        bail!(
            "--adopt takes the command, session, socket and recording from the hand-off file; \
             none of them may be given with it"
        );
    }
    let handoff = Handoff::read(&file)?;
    let predecessor = handoff.check_predecessor(process_is_alive)?;
    // Only one runner takes a generation: a second one started from the same
    // hand-off must not also write the recording and the socket.
    let manifests = ah_core::task_manager_wire::runner_manifests_dir();
    let claim = manifests.join(format!(
        "{}.claim",
        ah_core::task_manager_wire::runner_generation_manifest_file_name(
            &handoff.session_id,
            handoff.runner_generation
        )
        .trim_end_matches(".json")
    ));
    Handoff::claim(&claim, std::process::id(), process_is_alive)?;
    // Another live recorder serving the socket would make this one bind a
    // private socket of its own instead (`claim_session_socket`): for an
    // adopter that means two runners for one session.
    if ah_recorder::passthrough_recorder::session_socket_is_served(&handoff.session_socket) {
        let _ = std::fs::remove_file(&claim);
        bail!(
            "the session socket {} is served by a live runner",
            handoff.session_socket.display()
        );
    }

    args.session_id = Some(handoff.session_id.clone());
    args.command = handoff.command;
    args.args = handoff.args;
    // The old runner's own launch settled where the agent file goes and named
    // it in the environment; this runner settles it again (and a new
    // launch records the new executable in it), so the old assignment goes.
    args.env_vars.extend(
        handoff
            .environment
            .into_iter()
            .filter(|(key, _)| key != ah_agents::agent_record::AGENT_FILE_ENV)
            .map(|(key, value)| format!("{key}={value}")),
    );
    args.session_socket = Some(handoff.session_socket.to_string_lossy().into_owned());
    args.out_file = handoff.recording;
    args.cols = Some(handoff.pty_cols);
    args.rows = Some(handoff.pty_rows);
    if let Some(workspace) = &handoff.adopted.workspace {
        std::env::set_current_dir(workspace)
            .with_context(|| format!("entering the adopted workspace {}", workspace.display()))?;
        args.repo = Some(workspace.to_string_lossy().into_owned());
    }
    args.runner_manifest = Some(ah_core::task_manager_wire::runner_manifests_dir().join(
        ah_core::task_manager_wire::runner_generation_manifest_file_name(
            args.session_id.as_deref().unwrap_or_default(),
            handoff.runner_generation,
        ),
    ));
    args.adoption.adopted = Some(Adopted {
        runner_generation: handoff.runner_generation,
        predecessor_manifest: handoff.predecessor_manifest,
        resources: handoff.adopted,
        last_emitted_frame_seq: predecessor.last_emitted_frame_seq,
        claim,
    });
    Ok(())
}

/// Whether process `pid` runs. Where that cannot be told (not Unix), it does:
/// the predecessor must then say `final`.
fn process_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 sends nothing; `kill` only reports whether the
        // process exists and may be signalled.
        let result = unsafe { libc::kill(pid, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}
