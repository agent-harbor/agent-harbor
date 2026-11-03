// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah health fix-proxy-trust`: the plan, the conversation and the changes
//! (RLP-AREQ4; `specs/CLI/repo.md` § ah health fix-proxy-trust,
//! `specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody, "The
//! repair command").
//!
//! For each failing check, in this order, the repair says what it will
//! change and why, asks `[y/N]`, and only then changes it:
//!
//! 1. create a missing device CA (or replace one whose key is gone), its key
//!    straight into the OS store;
//! 2. move a key kept in a file into the OS store (stored, read back and
//!    compared), and then, as a separate question, delete the file;
//! 3. restore a stored key's Keychain access list to this installation's
//!    binaries;
//! 4. on macOS, trust each current CA for SSL and remove the trust of the
//!    stale CAs Agent Harbor added. These changes need an administrator
//!    authorization that macOS shows in its own dialog on the Mac's screen,
//!    to `security` run as this user (decision Q107); when the session
//!    cannot answer it ([`super::system_trust::SessionSignals::reach`]) they
//!    are not asked about or attempted, and fail with a message naming the
//!    Mac's own screen and Screen Sharing.
//!
//! A run exits `1` ([`RepairReport::exit_code`]) when a check still fails or
//! a change failed or was declined.
//!
//! It never trusts a CA without the name constraints, nor a remote CA that
//! was not verified against the server's fingerprint report just now, and it
//! never turns certificate verification off. In [`Mode::Explain`] (`--dry-run`,
//! or no terminal) every change is described and none is made.

use serde::Serialize;

use super::record::TrustRecord;
use super::system_trust::{
    Diagnosis, FailureReason, PromptReach, SessionSignals, TrustState,
    delete_from_system_keychain_hint, diagnose, needs_console_user_message, sha1_hex,
};
use super::{
    CaCheck, CaRole, CaState, ProxyTrustContext, checks, inspect_with, pem_to_der, server_report,
};
use ah_proxy_ca_custody::{BuildPartition, CA_KEY_CREDENTIAL_NAME};
use llm_api_proxy::remote::ca;
use llm_api_proxy::remote::{CredentialEvidence, KeyLocation};

/// A change the repair can make (`action` in the JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Create (or replace) the device CA.
    CreateDeviceCa,
    /// Copy a file-stored key into the OS store.
    MoveKeyToOsStore,
    /// Delete the key file once the store holds the identical key.
    DeleteKeyFile,
    /// Re-create a stored key with this installation's access list.
    RestrictKeyAccess,
    /// Trust a current CA for SSL.
    TrustCa,
    /// Remove the trust of a stale CA Agent Harbor added.
    UntrustStaleCa,
}

/// What became of a change (`outcome` in the JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// Made.
    Done,
    /// The operator answered no.
    Declined,
    /// Attempted and failed.
    Failed,
    /// Not attempted (explain mode, or impossible on this host).
    Skipped,
}

/// One change and its outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// Which CA.
    pub ca: CaRole,
    /// Its fingerprint, when known.
    pub sha256: Option<String>,
    /// The change.
    pub action: Action,
    /// What became of it.
    pub outcome: Outcome,
    /// Why it failed or was skipped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The known cause of a failed trust change (decision Q102), such as
    /// `needs-console-user` when nobody could answer the macOS authorization
    /// prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<FailureReason>,
}

/// Why a change failed: what the operator is told, and the known cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeError {
    detail: String,
    reason: Option<FailureReason>,
}

impl From<String> for ChangeError {
    fn from(detail: String) -> Self {
        Self {
            detail,
            reason: None,
        }
    }
}

impl From<Diagnosis> for ChangeError {
    fn from(diagnosis: Diagnosis) -> Self {
        Self {
            detail: diagnosis.message,
            reason: diagnosis.reason,
        }
    }
}

/// The result of a run: the checks afterwards and the changes.
#[derive(Debug, Clone, Serialize)]
pub struct RepairReport {
    /// The proxy trust checks after the run.
    pub checks: Vec<CaCheck>,
    /// Every change considered, in order.
    pub changes: Vec<Change>,
}

impl RepairReport {
    /// `0` when every check passes and no change failed or was declined,
    /// `1` otherwise (`specs/CLI/repo.md` § ah health fix-proxy-trust,
    /// "Output and exit codes"). A change that did not happen fails the run
    /// even when the checks read afterwards pass: a repair command that did
    /// not repair must not report success to a script or a rollout.
    pub fn exit_code(&self) -> i32 {
        let checks_pass = self.checks.iter().all(CaCheck::passes);
        let changes_made = self
            .changes
            .iter()
            .all(|change| !matches!(change.outcome, Outcome::Failed | Outcome::Declined));
        if checks_pass && changes_made { 0 } else { 1 }
    }

    /// The distinct explanations of the changes that failed for a known
    /// cause (decision Q102), to repeat after the summary.
    pub fn failure_explanations(&self) -> Vec<&str> {
        let mut explanations: Vec<&str> = Vec::new();
        for change in &self.changes {
            if change.outcome != Outcome::Failed || change.reason.is_none() {
                continue;
            }
            match change.detail.as_deref() {
                Some(detail) if !explanations.contains(&detail) => explanations.push(detail),
                _ => {}
            }
        }
        explanations
    }
}

/// Whether changes are made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Explain and ask before each change; make the accepted ones.
    Apply,
    /// Explain every change and make none (`--dry-run`, or no terminal).
    Explain,
}

/// The operator: told what will change, and asked.
pub trait Conversation {
    /// Tell the operator something.
    fn say(&mut self, text: &str);
    /// Ask whether to make `action`; `true` only for an explicit yes.
    fn confirm(&mut self, action: Action, question: &str) -> bool;
}

/// Run the repair.
pub async fn repair(
    ctx: &ProxyTrustContext,
    conversation: &mut dyn Conversation,
    mode: Mode,
) -> RepairReport {
    let mut run = Run {
        ctx,
        conversation,
        mode,
        changes: Vec::new(),
        blocked: None,
        notice: None,
        session: SessionSignals::default(),
    };
    // Asked once, and only when it decides whether a remote CA Agent Harbor
    // trusted earlier was replaced: never removed on an unavailable report
    // (decision Q105).
    let report = server_report(ctx).await;
    let inspect = |ctx: &ProxyTrustContext| inspect_with(ctx, report.as_ref());
    let initial = inspect(ctx);
    if initial
        .iter()
        .map(|state| state.check(ctx.key_store.store_name()))
        .all(|check| check.passes())
    {
        run.conversation.say("Every proxy trust check passes; nothing to change.");
        return RepairReport {
            checks: checks(ctx, &initial),
            changes: Vec::new(),
        };
    }
    if mode == Mode::Explain {
        run.conversation
            .say("No change is made (dry run, or no terminal); the repair would:");
    }

    // 1. The device CA.
    let mut device_planned = false;
    if let Some(local) = initial.iter().find(|state| state.role == CaRole::Local) {
        device_planned = run.device_ca(local);
    }

    // 2 and 3. Key custody.
    let states = if mode == Mode::Apply {
        inspect(ctx)
    } else {
        initial.clone()
    };
    for state in states.iter().filter(|state| !state.stale && state.cert_pem.is_some()) {
        run.key_custody(state);
    }

    // 4. Trust (macOS).
    if ctx.system_trust.is_some() {
        let states = if mode == Mode::Apply {
            inspect(ctx)
        } else {
            initial.clone()
        };
        run.trust(&states, device_planned).await;
    }

    let final_states = if mode == Mode::Apply {
        inspect(ctx)
    } else {
        initial
    };
    RepairReport {
        checks: checks(ctx, &final_states),
        changes: run.changes,
    }
}

struct Run<'a> {
    ctx: &'a ProxyTrustContext,
    conversation: &'a mut dyn Conversation,
    mode: Mode,
    changes: Vec<Change>,
    /// Set by step 4 when no trust change can be made because nobody can
    /// answer the macOS authorization prompt (decision Q102): the message.
    blocked: Option<String>,
    /// What step 4 tells the operator about the authorization prompt before
    /// the first trust change, once.
    notice: Option<String>,
    /// The session the trust changes run in (step 4).
    session: SessionSignals,
}

fn short(sha256: Option<&str>) -> String {
    sha256
        .map(|sha| sha[..sha.len().min(16)].to_string())
        .unwrap_or_else(|| "(new)".to_string())
}

/// Whether `action` changes the system trust settings, which needs the
/// macOS authorization dialog.
const fn needs_authorization_prompt(action: Action) -> bool {
    matches!(action, Action::TrustCa | Action::UntrustStaleCa)
}

impl Run<'_> {
    /// Explain a change, ask, and (when accepted) make it with `make`.
    ///
    /// A trust change while [`Run::blocked`] is set is not asked about and
    /// not attempted: it fails with the reason (decision Q102), since asking
    /// for something that cannot happen would only hide why it did not.
    fn propose(
        &mut self,
        ca: CaRole,
        sha256: Option<&str>,
        action: Action,
        explanation: &str,
        question: &str,
        make: &mut dyn FnMut() -> Result<(), ChangeError>,
    ) -> Outcome {
        if needs_authorization_prompt(action) {
            if let Some(notice) = self.notice.take() {
                self.conversation.say(&notice);
            }
        }
        self.conversation.say(explanation);
        let (outcome, error) = match self.mode {
            Mode::Explain => (Outcome::Skipped, None),
            Mode::Apply if needs_authorization_prompt(action) && self.blocked.is_some() => {
                let message = self.blocked.clone().unwrap_or_default();
                self.conversation.say(
                    "  Not attempted: nobody can answer the macOS administrator authorization from \
                     this session (see above).",
                );
                (
                    Outcome::Failed,
                    Some(ChangeError {
                        detail: message,
                        reason: Some(FailureReason::NeedsConsoleUser),
                    }),
                )
            }
            Mode::Apply if !self.conversation.confirm(action, question) => {
                self.conversation.say("  Declined; nothing changed.");
                (Outcome::Declined, None)
            }
            Mode::Apply => match make() {
                Ok(()) => {
                    self.conversation.say("  Done.");
                    (Outcome::Done, None)
                }
                Err(error) => {
                    self.conversation.say(&format!("  Failed: {}", error.detail));
                    (Outcome::Failed, Some(error))
                }
            },
        };
        let (detail, reason) = match error {
            Some(error) => (Some(error.detail), error.reason),
            None => (None, None),
        };
        self.changes.push(Change {
            ca,
            sha256: sha256.map(str::to_string),
            action,
            outcome,
            detail,
            reason,
        });
        outcome
    }

    /// Record a change that cannot be made on this host.
    fn impossible(&mut self, ca: CaRole, sha256: Option<&str>, action: Action, why: String) {
        self.conversation.say(&format!("Cannot {}: {why}", describe_action(action)));
        self.changes.push(Change {
            ca,
            sha256: sha256.map(str::to_string),
            action,
            outcome: Outcome::Skipped,
            detail: Some(why),
            reason: None,
        });
    }

    /// Step 1. Returns whether a device CA creation was proposed.
    fn device_ca(&mut self, local: &CaState) -> bool {
        let replace = match (&local.cert_pem, local.key) {
            (None, _) => false,
            (Some(_), Some(KeyLocation::Missing)) if local.store_problem.is_none() => true,
            (Some(_), _) => match &local.name_constrained {
                Some(Err(_)) => true,
                _ => return false,
            },
        };
        let store = self.ctx.key_store.store_name();
        let explanation = if replace {
            format!(
                "Replace {} {}: its private key is missing or it lacks the required name \
                 constraints. A new CA is created, name-constrained to the intercepted provider \
                 hosts, with its private key stored straight in {store} (no key file); the old \
                 CA's trust, if Agent Harbor added it, is removed below.",
                CaRole::Local.describe(),
                short(local.sha256.as_deref())
            )
        } else {
            format!(
                "Create {}: a CA name-constrained to the intercepted provider hosts, used by the \
                 local capture proxy for every agent ah launches here. Its private key goes \
                 straight into {store}, readable only by ah and llm-api-proxy; no key file is \
                 written.",
                CaRole::Local.describe()
            )
        };
        let device = self.ctx.device_ca();
        self.propose(
            CaRole::Local,
            local.sha256.as_deref(),
            Action::CreateDeviceCa,
            &explanation,
            "Create the device CA? [y/N] ",
            &mut || {
                let result = if replace {
                    device.rotate(&[]).map(|_| ())
                } else {
                    device.load_or_generate(&[]).map(|_| ())
                };
                result.map_err(|error| ChangeError::from(error.to_string()))
            },
        );
        true
    }

    /// Steps 2 and 3 for one CA with a certificate.
    fn key_custody(&mut self, state: &CaState) {
        if state.dir.is_none() {
            return;
        }
        let sha = state.sha256.clone();
        let store = self.ctx.key_store.store_name();
        let key_file = state.key_file().map(|path| path.display().to_string()).unwrap_or_default();
        let state_dir =
            state.dir.as_deref().map(|dir| dir.display().to_string()).unwrap_or_default();
        let ca_dir = match state.role {
            CaRole::Local => self.ctx.device_ca(),
            _ => match self.ctx.serve_remote() {
                Some(dir) => dir,
                None => return,
            },
        };
        match state.key {
            Some(KeyLocation::File) => {
                if state.store_unavailable() {
                    let why =
                        state.store_problem.as_ref().map(ToString::to_string).unwrap_or_default();
                    let mut detail = format!(
                        "this host has no OS secret store ({why}); the key stays in {key_file}"
                    );
                    if state.role == CaRole::ServeRemote {
                        detail.push_str(&systemd_credential_steps(&key_file, &state_dir));
                    }
                    self.impossible(state.role, sha.as_deref(), Action::MoveKeyToOsStore, detail);
                    return;
                }
                let moved = self.propose(
                    state.role,
                    sha.as_deref(),
                    Action::MoveKeyToOsStore,
                    &format!(
                        "Move the private key of {} {} from {key_file} into {store}. It is \
                         stored, read back and compared; the file is left in place until you \
                         confirm its deletion separately.",
                        state.role.describe(),
                        short(sha.as_deref())
                    ),
                    "Move the key into the OS secret store? [y/N] ",
                    &mut || {
                        ca_dir
                            .move_key_file_to_store()
                            .map(|_| ())
                            .map_err(|e| ChangeError::from(e.to_string()))
                    },
                );
                if moved == Outcome::Done || self.mode == Mode::Explain {
                    self.delete_file(state, &ca_dir, &key_file);
                }
            }
            Some(KeyLocation::SystemdCredentialAndFile)
                if state.credential != Some(CredentialEvidence::Read) =>
            {
                // Only serve-remote's record says the credential holds the
                // key; deleting the file on that alone could lose the only
                // copy (decision Q62). The deletion runs where the credential
                // is read again, as the unit's next start reads it.
                self.impossible(
                    state.role,
                    sha.as_deref(),
                    Action::DeleteKeyFile,
                    format!(
                        "serve-remote recorded loading this CA's key from the systemd credential \
                         {CA_KEY_CREDENTIAL_NAME}, but this command cannot read the credential to \
                         confirm it still holds the key, so {key_file} is kept. To delete it, \
                         run this command where the credential is decrypted as at the unit's \
                         start: {}",
                        credential_context_command(&state_dir)
                    ),
                );
            }
            Some(KeyLocation::OsStoreAndFile | KeyLocation::SystemdCredentialAndFile) => {
                self.delete_file(state, &ca_dir, &key_file);
            }
            Some(KeyLocation::Missing) if state.role == CaRole::ServeRemote => self.impossible(
                state.role,
                sha.as_deref(),
                Action::MoveKeyToOsStore,
                "the serve-remote CA's private key is gone; create a new CA with `llm-api-proxy \
                 serve-remote rotate-ca`"
                    .to_string(),
            ),
            _ => {}
        }
        if matches!(
            state.key,
            Some(KeyLocation::OsStore | KeyLocation::OsStoreAndFile)
        ) && (state.access.as_ref().and_then(|access| access.problem()).is_some()
            || state.key_unreadable.is_some())
        {
            let key_store = self.ctx.key_store.clone();
            let fingerprint = sha.clone().unwrap_or_default();
            // Decision Q108: the read below is this build's one approval.
            // "Always Allow" adds it to the item's access list and partition
            // list; the item is then re-created as this build's, which a
            // build outside the partition list could not delete.
            // A team-signed build re-creates the item in its team's
            // partition, which later builds of the team share: this is the
            // last approval. An ad-hoc build binds it to itself alone.
            let readers = match &state.build_partition {
                Some(BuildPartition::Team(team)) => format!(
                    "this build of ah and later builds signed by the Apple team {team} may read \
                     it without a prompt"
                ),
                _ => "this installation's ah may read it without a prompt".to_string(),
            };
            self.propose(
                state.role,
                sha.as_deref(),
                Action::RestrictKeyAccess,
                &format!(
                    "Re-create the Keychain item of {} {} so that {readers}. macOS first asks \
                     you to allow this build of ah to read the old item: choose \"Always \
                     Allow\".",
                    state.role.describe(),
                    short(sha.as_deref())
                ),
                "Restore the key's access list? [y/N] ",
                &mut || {
                    let key = key_store
                        .get(&fingerprint)
                        .map_err(|error| error.to_string())?
                        .ok_or_else(|| "the key is no longer in the store".to_string())?;
                    key_store
                        .put(&fingerprint, &key)
                        .map_err(|error| ChangeError::from(error.to_string()))
                },
            );
        }
    }

    fn delete_file(
        &mut self,
        state: &CaState,
        ca_dir: &llm_api_proxy::remote::CaStateDir,
        key_file: &str,
    ) {
        let store = self.ctx.key_store.store_name();
        let holder = match &state.credential {
            Some(CredentialEvidence::Read) => format!(
                "the systemd credential {CA_KEY_CREDENTIAL_NAME} holds the identical key (read \
                 again right before the file is deleted). Keep the encrypted credential: after \
                 the deletion it is the only copy of the key"
            ),
            // A record alone never reaches here (see `key_custody`); with a
            // store holding the key too, the store is what is checked.
            Some(CredentialEvidence::Reported { .. }) | None => format!(
                "{store} holds the identical key (checked again right before the file is deleted)"
            ),
        };
        self.propose(
            state.role,
            state.sha256.as_deref(),
            Action::DeleteKeyFile,
            &format!(
                "Delete {key_file}: {holder}. Until it is deleted any process of this user can \
                 read the key."
            ),
            "Delete the key file? [y/N] ",
            &mut || ca_dir.delete_key_file().map_err(|error| ChangeError::from(error.to_string())),
        );
    }

    /// Read the session the trust changes run in, and decide whether the
    /// macOS authorization prompt can be answered from it (decision Q102).
    fn assess_session(&mut self, system_trust: &dyn super::system_trust::SystemTrust) {
        self.session = system_trust.session();
        match self.session.reach() {
            PromptReach::Unreachable { why } => {
                let message = needs_console_user_message(&why);
                self.notice = Some(message.clone());
                self.blocked = Some(message);
            }
            PromptReach::OnTheMacsScreen { why } => {
                self.notice = Some(format!(
                    "The trust changes below need an administrator authorization that macOS shows \
                     in its own dialog on the Mac's screen, and {why}: answer it there or over Screen \
                     Sharing. If nobody can, the changes fail and nothing is changed."
                ));
            }
            PromptReach::Here => {}
        }
    }

    /// Step 4.
    async fn trust(&mut self, states: &[CaState], device_planned: bool) {
        let Some(system_trust) = self.ctx.system_trust.clone() else {
            return;
        };
        self.assess_session(system_trust.as_ref());
        let record_path = self.ctx.record_path();
        for state in states {
            if state.stale {
                let (Some(pem), Some(sha)) = (state.cert_pem.clone(), state.sha256.clone()) else {
                    continue;
                };
                let trust = system_trust.clone();
                let path = record_path.clone();
                let session = self.session.clone();
                self.propose(
                    state.role,
                    Some(&sha),
                    Action::UntrustStaleCa,
                    &format!(
                        "Remove the trust of {} {} that Agent Harbor added earlier: it has been \
                         replaced (security remove-trusted-cert -d, run as you; macOS asks for an \
                         administrator's name and password in its own dialog on the Mac's \
                         screen), and delete it from your login keychain. If an earlier version put a \
                         copy into the System keychain, that copy stays there, untrusted; deleting \
                         it needs root: `{}`.",
                        state.role.describe(),
                        short(Some(&sha)),
                        pem_to_der(&pem)
                            .map(|der| delete_from_system_keychain_hint(&sha1_hex(&der)))
                            .unwrap_or_default()
                    ),
                    "Remove the stale trust? [y/N] ",
                    &mut || {
                        trust
                            .untrust(&pem, &sha)
                            .map_err(|error| ChangeError::from(diagnose(&error, &session)))?;
                        let mut record = TrustRecord::load(&path).map_err(|e| e.to_string())?;
                        record.remove(&sha);
                        record.save(&path).map_err(|e| ChangeError::from(e.to_string()))
                    },
                );
                continue;
            }
            match state.role {
                CaRole::Local => {
                    let trusted = matches!(state.trust, Some(Ok(TrustState::Trusted)));
                    if trusted {
                        continue;
                    }
                    if state.cert_pem.is_none() && !(device_planned && self.mode == Mode::Explain) {
                        continue;
                    }
                    if let Some(Err(reason)) = &state.name_constrained {
                        self.impossible(
                            state.role,
                            state.sha256.as_deref(),
                            Action::TrustCa,
                            format!("it lacks the required name constraints ({reason})"),
                        );
                        continue;
                    }
                    let pem = state.cert_pem.clone();
                    let sha = state.sha256.clone();
                    self.trust_one(CaRole::Local, pem, sha, &system_trust, &record_path);
                }
                CaRole::Remote => {
                    if matches!(state.trust, Some(Ok(TrustState::Trusted))) {
                        continue;
                    }
                    let Some(remote) = self.ctx.remote.clone() else {
                        continue;
                    };
                    // Only a certificate verified just now against the
                    // server's fingerprint report is trusted.
                    let verified = match self.mode {
                        Mode::Explain => Ok(state.cert_pem.clone()),
                        // Nothing can be trusted from this session: the
                        // change fails without fetching (decision Q102).
                        Mode::Apply if self.blocked.is_some() => Ok(state.cert_pem.clone()),
                        Mode::Apply => remote.verified().await.map(Some),
                    };
                    match verified {
                        Err(error) => self.impossible(
                            state.role,
                            state.sha256.as_deref(),
                            Action::TrustCa,
                            format!(
                                "the CA of {} could not be verified against the server's report: \
                                 {error}",
                                remote.proxy_url()
                            ),
                        ),
                        Ok(pem) => {
                            let sha = pem
                                .as_deref()
                                .and_then(|pem| ca::inspect(pem).ok())
                                .map(|i| i.sha256);
                            let already = pem
                                .as_deref()
                                .and_then(|pem| pem_to_der(pem).ok())
                                .is_some_and(|der| {
                                    matches!(system_trust.state(&der), Ok(TrustState::Trusted))
                                });
                            if !already {
                                self.trust_one(
                                    CaRole::Remote,
                                    pem,
                                    sha.or(state.sha256.clone()),
                                    &system_trust,
                                    &record_path,
                                );
                            }
                        }
                    }
                }
                CaRole::ServeRemote => {}
            }
        }
    }

    fn trust_one(
        &mut self,
        role: CaRole,
        pem: Option<String>,
        sha: Option<String>,
        system_trust: &std::sync::Arc<dyn super::system_trust::SystemTrust>,
        record_path: &std::path::Path,
    ) {
        let trust = system_trust.clone();
        let path = record_path.to_path_buf();
        let session = self.session.clone();
        let (pem_for_make, sha_for_make) = (pem.clone(), sha.clone());
        self.propose(
            role,
            sha.as_deref(),
            Action::TrustCa,
            &format!(
                "Trust {} {} for SSL in the admin trust settings, with the certificate in your \
                 login keychain (security add-trusted-cert -d -r trustRoot -p ssl, run as you), \
                 so agents that verify only against the system trust settings \
                 (Go agents such as agy) accept the proxy. The CA is name-constrained: it can \
                 vouch only for the intercepted provider hosts and the proxy's own names. macOS asks \
                 for an administrator's name and password in its own dialog on the Mac's screen; \
                 nothing runs as root.",
                role.describe(),
                short(sha.as_deref())
            ),
            "Trust this CA? [y/N] ",
            &mut || {
                let (Some(pem), Some(sha)) = (pem_for_make.as_deref(), sha_for_make.as_deref())
                else {
                    return Err("the certificate is not available".to_string().into());
                };
                let inspected = ca::inspect(pem).map_err(|error| error.to_string())?;
                if inspected.sha256 != sha {
                    return Err("the certificate changed since it was checked".to_string().into());
                }
                // Never a CA without the name constraints.
                let declared = match role {
                    CaRole::Local => Vec::new(),
                    _ => inspected
                        .name_constraints
                        .as_ref()
                        .map(|extension| ca::declared_public_names(&extension.constraints))
                        .unwrap_or_default(),
                };
                ca::require_name_constrained(&inspected, &declared)
                    .map_err(|error| error.to_string())?;
                trust
                    .trust(pem, sha)
                    .map_err(|error| ChangeError::from(diagnose(&error, &session)))?;
                let mut record = TrustRecord::load(&path).map_err(|e| e.to_string())?;
                record.add(role, sha, pem);
                record.save(&path).map_err(|e| ChangeError::from(e.to_string()))
            },
        );
    }
}

/// How an operator keeps a serve-remote key on a headless Linux host as a
/// systemd credential instead of `key_file` (decision Q62,
/// `specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody, "A headless
/// Linux proxy host"). The commands need root, which this command never
/// obtains, so it only names them.
fn systemd_credential_steps(key_file: &str, state_dir: &str) -> String {
    format!(
        ". On a headless Linux host, keep it as an encrypted systemd credential instead: as root, \
         `systemd-creds encrypt --with-key=host+tpm2 --name={CA_KEY_CREDENTIAL_NAME} {key_file} \
         /etc/credstore.encrypted/{CA_KEY_CREDENTIAL_NAME}` (`--with-key=host` without a TPM2), \
         add `LoadCredentialEncrypted={CA_KEY_CREDENTIAL_NAME}:/etc/credstore.encrypted/\
         {CA_KEY_CREDENTIAL_NAME}` to the serve-remote unit, restart it, and delete the file by \
         running this command where the credential is decrypted as at the unit's start: {}",
        credential_context_command(state_dir)
    )
}

/// The command that runs `fix-proxy-trust` in the serve-remote unit's
/// credential context (decision Q62): a transient unit with the same user
/// and the same `LoadCredentialEncrypted=`, so the service manager decrypts
/// the credential exactly as the next start of the unit will, and this
/// command reads it before deleting `ca-key.pem`. `--pty` keeps the
/// confirmation interactive.
fn credential_context_command(state_dir: &str) -> String {
    format!(
        "as root, `systemd-run --pty --wait --collect -p User=<the unit's User=> -p \
         LoadCredentialEncrypted={CA_KEY_CREDENTIAL_NAME}:/etc/credstore.encrypted/\
         {CA_KEY_CREDENTIAL_NAME} ah health fix-proxy-trust --proxy-state-dir {state_dir}` (the \
         same User= and LoadCredentialEncrypted= path as the unit)"
    )
}

fn describe_action(action: Action) -> &'static str {
    match action {
        Action::CreateDeviceCa => "create the device CA",
        Action::MoveKeyToOsStore => "move the key into the OS secret store",
        Action::DeleteKeyFile => "delete the key file",
        Action::RestrictKeyAccess => "restore the key's access list",
        Action::TrustCa => "trust the CA",
        Action::UntrustStaleCa => "remove the stale CA's trust",
    }
}
