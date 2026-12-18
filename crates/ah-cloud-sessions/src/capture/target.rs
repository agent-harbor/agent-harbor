// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a capture observes: a session Agent Harbor launched, or an existing
//! remote session attached by id or URL (CACP-AREQ2), and the resume cursor
//! a capture starts from (CACP-AREQ5).

use serde::{Deserialize, Serialize};

use crate::service::ServiceId;

/// The longest external session id accepted (provider ids are well under it).
pub const MAX_EXTERNAL_ID_LEN: usize = 200;

/// `ah cloud attach --service <service> <id-or-url>` /
/// `POST /api/v1/cloud/sessions/attach`: an existing remote session named by
/// the provider's id or by its web URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachSpec {
    /// The provider.
    pub service: ServiceId,
    /// The provider's session id, or a URL whose last path segment is it
    /// (`https://cursor.com/agents/bc-…`, `https://claude.ai/code/session_…`).
    pub external_id_or_url: String,
    /// The account label the capture authenticates as, when the operator
    /// names one (never a credential).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// An [`AttachSpec`] that names no usable session.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AttachSpecError {
    /// Empty after trimming.
    #[error("the session id or URL is empty")]
    Empty,
    /// A URL that is not `https`, or names no path segment to take the id
    /// from.
    #[error("{0:?} is not an https session URL with the session id as its last path segment")]
    BadUrl(String),
    /// The id holds characters no provider id holds, or is too long.
    #[error("{0:?} is not a session id (1 to {MAX_EXTERNAL_ID_LEN} of A-Z a-z 0-9 . _ : -)")]
    BadId(String),
}

impl AttachSpec {
    /// The provider session id this spec names: the value itself, or the
    /// last non-empty path segment of an `https` URL. The id is validated
    /// either way, so it is safe in a file name, a log line and a key.
    pub fn external_session_id(&self) -> Result<String, AttachSpecError> {
        resolve_external_id(&self.external_id_or_url)
    }

    /// The capture target this spec resolves to.
    pub fn resolve(&self) -> Result<CaptureTarget, AttachSpecError> {
        Ok(CaptureTarget {
            service: self.service,
            external_session_id: self.external_session_id()?,
            account: self.account.clone(),
            origin: CaptureOrigin::Attached,
        })
    }
}

/// See [`AttachSpec::external_session_id`].
pub fn resolve_external_id(value: &str) -> Result<String, AttachSpecError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(AttachSpecError::Empty);
    }
    let id = if value.contains("://") {
        let url = url::Url::parse(value).map_err(|_| AttachSpecError::BadUrl(value.into()))?;
        if url.scheme() != "https" || url.host_str().is_none() {
            return Err(AttachSpecError::BadUrl(value.into()));
        }
        url.path_segments()
            .and_then(|mut segments| segments.rfind(|s| !s.is_empty()))
            .map(str::to_owned)
            .ok_or_else(|| AttachSpecError::BadUrl(value.into()))?
    } else {
        value.to_owned()
    };
    if is_valid_external_id(&id) {
        Ok(id)
    } else {
        Err(AttachSpecError::BadId(id))
    }
}

/// Whether `id` is a plausible provider session id.
pub fn is_valid_external_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_EXTERNAL_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
        && id != "."
        && id != ".."
}

/// How a capture's session came to be observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureOrigin {
    /// Agent Harbor launched it (`session/new`): capture from turn 0.
    Launched,
    /// It existed already (`session/load`, `ah cloud attach`): replay its
    /// history, then follow it live.
    Attached,
}

/// The remote session one capture observes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureTarget {
    pub service: ServiceId,
    pub external_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub origin: CaptureOrigin,
}

impl CaptureTarget {
    /// A target for a session Agent Harbor launched.
    pub fn launched(service: ServiceId, external_session_id: impl Into<String>) -> Self {
        Self {
            service,
            external_session_id: external_session_id.into(),
            account: None,
            origin: CaptureOrigin::Launched,
        }
    }
}

/// Where a capture resumes (CACP-AREQ5): the highest provider sequence
/// already recorded and the provider's own opaque cursor (a page token, an
/// `after` event id), when it has one. A fresh capture starts from
/// [`CaptureCursor::default`], i.e. the session's first event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureCursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub high_water_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_cursor: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_urls_resolve_to_the_same_id() {
        for (input, want) in [
            ("bc-1234abcd", "bc-1234abcd"),
            ("  bc-1234abcd \n", "bc-1234abcd"),
            ("https://cursor.com/agents/bc-1234abcd", "bc-1234abcd"),
            ("https://cursor.com/agents/bc-1234abcd/", "bc-1234abcd"),
            (
                "https://claude.ai/code/session_01AbC?tab=1",
                "session_01AbC",
            ),
            (
                "https://chatgpt.com/codex/tasks/task_e_68f0#x",
                "task_e_68f0",
            ),
        ] {
            assert_eq!(resolve_external_id(input).as_deref(), Ok(want), "{input}");
        }
    }

    #[test]
    fn unusable_targets_are_refused() {
        assert_eq!(resolve_external_id("  "), Err(AttachSpecError::Empty));
        assert!(matches!(
            resolve_external_id("http://cursor.com/agents/bc-1"),
            Err(AttachSpecError::BadUrl(_))
        ));
        assert!(matches!(
            resolve_external_id("https://cursor.com/"),
            Err(AttachSpecError::BadUrl(_))
        ));
        assert!(matches!(
            resolve_external_id("../../etc/passwd"),
            Err(AttachSpecError::BadId(_))
        ));
        assert!(matches!(
            resolve_external_id(".."),
            Err(AttachSpecError::BadId(_))
        ));
        assert!(matches!(
            resolve_external_id(&"a".repeat(MAX_EXTERNAL_ID_LEN + 1)),
            Err(AttachSpecError::BadId(_))
        ));
    }
}
