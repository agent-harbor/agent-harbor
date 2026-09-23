// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal fences outlive database connections and process instances. Their
//! filename is the ledger's domain-separated private-capability digest, NOT a
//! public session ID: a bogus release before first pin cannot poison a real
//! obligation. No time-based expiry can safely remove this fence.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct TerminalRelease {
    schema_version: u32,
    authority_digest: String,
    obligation_id: String,
    session_id: String,
    capsule_revision: String,
    payloads: BTreeMap<String, ActivationPayloadIdentity>,
}

impl TerminalRelease {
    pub(super) fn new(
        obligation_id: &str,
        session_id: &str,
        capsule_revision: &str,
        payloads: &[ActivationPayloadIdentity],
        authority_digest: &str,
    ) -> Result<Self, ActivationStoreError> {
        if [obligation_id, session_id, capsule_revision]
            .iter()
            .any(|value| value.trim().is_empty())
            || payloads.is_empty()
        {
            return Err(ActivationStoreError::IncompleteObligationPayloadPlan);
        }
        let mut ordered = BTreeMap::new();
        for payload in payloads {
            if payload.component.trim().is_empty()
                || payload.version.trim().is_empty()
                || ordered.insert(payload.component.clone(), payload.clone()).is_some()
            {
                return Err(ActivationStoreError::IncompleteObligationPayloadPlan);
            }
            let root = match &payload.source {
                ActivationPayloadSource::ActivationStoreVersion => RuntimeRoot {
                    root: PathBuf::from(&payload.root),
                    source: RuntimeRootSource::ActivationStoreVersion {
                        version: VersionId::new(&payload.version)?,
                    },
                    gc_root: None,
                },
                ActivationPayloadSource::ImmutablePackageRoot { channel, gc_root } => {
                    if channel.trim().is_empty() {
                        return Err(ActivationStoreError::IncompleteObligationPayloadPlan);
                    }
                    RuntimeRoot {
                        root: PathBuf::from(&payload.root),
                        source: RuntimeRootSource::ImmutablePackageRoot {
                            channel: channel.clone(),
                        },
                        gc_root: gc_root.as_ref().map(PathBuf::from),
                    }
                }
            };
            validate_runtime_root(&root)?;
        }
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            authority_digest: authority_digest.to_owned(),
            obligation_id: obligation_id.to_owned(),
            session_id: session_id.to_owned(),
            capsule_revision: capsule_revision.to_owned(),
            payloads: ordered,
        })
    }

    fn filename(&self) -> String {
        // Created only from session_obligation_release_authority_digest.
        format!(
            "{}.json",
            self.authority_digest
                .strip_prefix("sha256:")
                .expect("validated capability digest")
        )
    }
}

impl ActivationStore {
    pub(super) fn terminal_release_locked(
        &self,
        expected: &TerminalRelease,
    ) -> Result<Option<TerminalRelease>, ActivationStoreError> {
        let path = self.root.join(TERMINAL_RELEASES).join(expected.filename());
        self.validate_managed_path(TERMINAL_RELEASES, &path)?;
        match read_json::<TerminalRelease>(&path) {
            Ok(marker) if marker == *expected => Ok(Some(marker)),
            Ok(_) => Err(ActivationStoreError::UnauthorizedObligationPayloadRelease),
            Err(ActivationStoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn publish_terminal_release_locked(
        &self,
        marker: &TerminalRelease,
    ) -> Result<(), ActivationStoreError> {
        if self.terminal_release_locked(marker)?.is_none() {
            let path = self.root.join(TERMINAL_RELEASES).join(marker.filename());
            // Complete synced JSON becomes visible before ANY pin unlink.
            // This is process-crash fencing, not directory/power-loss durability.
            if !write_json_if_absent(&path, marker)? {
                self.terminal_release_locked(marker)?;
            }
        }
        Ok(())
    }
}
