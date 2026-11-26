// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The typed intents (`specs/Intents.md` § The first intent forms) and the
//! validated ids they carry.

use std::fmt;

/// An id that passed its allow-list. Only the constructors make one, so an
/// intent never carries an id the layer did not validate.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ValidatedId(String);

impl ValidatedId {
    /// A session id, `^[A-Za-z0-9_-]{6,128}$`
    /// (`specs/Handling-AH-URL-Scheme.md` § Validation).
    pub fn session(id: &str) -> Option<Self> {
        let ok = (6..=128).contains(&id.len())
            && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
        ok.then(|| Self(id.to_string()))
    }

    /// The id of `task/<id>`: a session id, or a chat-history session id
    /// `<provider>:<profile>:<thread>` with no `..`.
    pub fn task_route(id: &str) -> Option<Self> {
        Self::session(id).or_else(|| is_chat_session_id(id).then(|| Self(id.to_string())))
    }

    /// A feedback request id, `^[A-Za-z0-9_.:-]{1,128}$`.
    pub fn feedback(id: &str) -> Option<Self> {
        let ok = (1..=128).contains(&id.len())
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'));
        ok.then(|| Self(id.to_string()))
    }

    /// A provider account id, 1 to 128 characters of `A-Z a-z 0-9 _ . : @ -`
    /// (`specs/Intents.md` § Switch a session's account).
    pub fn account(id: &str) -> Option<Self> {
        let ok = (1..=128).contains(&id.len())
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '@' | '-'));
        ok.then(|| Self(id.to_string()))
    }

    /// The id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ValidatedId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl fmt::Display for ValidatedId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `<provider>:<profile>:<thread>`, matching
/// `^[a-z0-9][a-z0-9_-]{0,31}:[a-z0-9][a-z0-9_@.-]{0,62}:[A-Za-z0-9_-]{1,128}$`
/// and not containing `..`.
fn is_chat_session_id(id: &str) -> bool {
    if id.contains("..") {
        return false;
    }
    let mut parts = id.split(':');
    let (Some(provider), Some(profile), Some(thread), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let head = |s: &str| s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit());
    let provider_ok = (1..=32).contains(&provider.len())
        && head(provider)
        && provider
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'));
    let profile_ok = (1..=63).contains(&profile.len())
        && head(profile)
        && profile.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '@' | '.' | '-')
        });
    let thread_ok = (1..=128).contains(&thread.len())
        && thread.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    provider_ok && profile_ok && thread_ok
}

/// The surface a page link asks for (`surface=app|tui`, AUL-AREQ2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkSurface {
    /// The Electron app.
    App,
    /// The TUI dashboard.
    Tui,
}

/// The editor a `task/<id>?ide=` link asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorRequest {
    /// Visual Studio Code.
    Vscode,
    /// Cursor.
    Cursor,
    /// Windsurf.
    Windsurf,
    /// Ask the user which editor.
    Ask,
}

impl EditorRequest {
    /// Read the `ide` parameter.
    pub fn from_wire(value: &str) -> Option<Self> {
        Some(match value {
            "vscode" => Self::Vscode,
            "cursor" => Self::Cursor,
            "windsurf" => Self::Windsurf,
            "ask" => Self::Ask,
            _ => return None,
        })
    }
}

/// What an open-a-page intent shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenPage {
    /// `task/<id>`: the task page, its feedback request, or its workspace in
    /// an editor.
    Task {
        /// The task or chat-history session.
        id: ValidatedId,
        /// `feedback=`: the feedback request to open.
        feedback: Option<ValidatedId>,
        /// `tui=1`.
        launch_tui: bool,
        /// `ide=` and the editor parameters carried to the editor opener.
        editor: Option<(EditorRequest, Vec<(String, String)>)>,
    },
    /// `shared/<id>?st=`: the session joiner.
    Shared {
        /// The shared session.
        session: ValidatedId,
        /// The opaque share token. Never logged.
        token: Option<String>,
        /// `host=`: the origin the share is reached at.
        host: Option<String>,
        /// `owner=`: a hint for the viewer's banner.
        owner_hint: Option<String>,
        /// `scope=`: a hint for the viewer's banner; it never decides a
        /// confirmation.
        scope_hint: Option<String>,
    },
    /// `portal/<page>` and its alias `account-limits`.
    Portal {
        /// The page's name in the portal table.
        page: &'static str,
    },
}

impl OpenPage {
    /// The page's target as `intent.open-page`'s `targets` scope names it.
    pub fn target(&self) -> PageTarget {
        match self {
            Self::Task { .. } => PageTarget::Task,
            Self::Shared { .. } => PageTarget::Shared,
            Self::Portal {
                page: "account-limits",
            } => PageTarget::AccountLimits,
            Self::Portal { .. } => PageTarget::Portal,
        }
    }
}

/// A target of `intent.open-page` (`specs/Intents.md` § Open a page).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageTarget {
    /// `task/<id>`.
    Task,
    /// `account-limits` (and `portal/account-limits`).
    AccountLimits,
    /// `shared/<id>`.
    Shared,
    /// Another `portal/<page>`.
    Portal,
}

impl PageTarget {
    /// The scope value's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::AccountLimits => "account-limits",
            Self::Shared => "shared",
            Self::Portal => "portal",
        }
    }
}

/// A popup of a session's status row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionPopup {
    /// The cost popup.
    Cost,
    /// The context breakdown.
    Context,
    /// The account popup.
    Account,
    /// The version popup.
    Version,
}

impl SessionPopup {
    /// Read the URL's `<popup>`.
    pub fn from_wire(value: &str) -> Option<Self> {
        Some(match value {
            "cost" => Self::Cost,
            "context" => Self::Context,
            "account" => Self::Account,
            "version" => Self::Version,
            _ => return None,
        })
    }

    /// The URL's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cost => "cost",
            Self::Context => "context",
            Self::Account => "account",
            Self::Version => "version",
        }
    }
}

/// The input box an `input-command/prepare` intent opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptSurface {
    /// The launcher.
    Launcher,
    /// The command palette of the focused session viewer, else the dashboard's.
    Palette,
}

/// One intent, validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// Open a page (today's forms).
    OpenPage {
        /// What it shows.
        page: OpenPage,
        /// The surface the link asks for, if any.
        surface: Option<LinkSurface>,
    },
    /// `session/<id>/popup/<popup>`.
    SessionPopup {
        /// The session.
        session: ValidatedId,
        /// Which popup.
        popup: SessionPopup,
    },
    /// `account/switch?session=<id>[&to=<account-id>]`.
    AccountSwitch {
        /// The session.
        session: ValidatedId,
        /// The account to switch to; the picker's recommendation when absent.
        to: Option<ValidatedId>,
    },
    /// `input-command/prepare?surface=…&text=…`.
    InputCommandPrepare {
        /// The input box.
        surface: PromptSurface,
        /// The command name the text starts with (an id or an alias).
        command: String,
        /// The text, exactly as it will be typed. Never logged.
        text: String,
    },
    /// `create?spec=`: its Create Flow Confirmation decides.
    Create {
        /// The payload's size; the payload itself stays with the URL handler.
        spec_bytes: usize,
    },
}

/// An intent form, as its capability names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Form {
    /// `intent.open-page`.
    OpenPage,
    /// `intent.session.open-popup`.
    SessionOpenPopup,
    /// `intent.account.switch`.
    AccountSwitch,
    /// `intent.input-command.prepare`.
    InputCommandPrepare,
    /// `create?spec=`, which is not offered to Extensions.
    Create,
}

impl Form {
    /// The form's name (`<form>` in `intent.<form>`, and in the audit log).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenPage => "open-page",
            Self::SessionOpenPopup => "session.open-popup",
            Self::AccountSwitch => "account.switch",
            Self::InputCommandPrepare => "input-command.prepare",
            Self::Create => "create",
        }
    }

    /// The capability an Extension needs for the form, or `None` for a form
    /// that is not offered to Extensions.
    pub fn capability(self) -> Option<&'static str> {
        Some(match self {
            Self::OpenPage => "intent.open-page",
            Self::SessionOpenPopup => "intent.session.open-popup",
            Self::AccountSwitch => "intent.account.switch",
            Self::InputCommandPrepare => "intent.input-command.prepare",
            Self::Create => return None,
        })
    }

    /// Every form, for exhaustive tests.
    pub const ALL: [Form; 5] = [
        Form::OpenPage,
        Form::SessionOpenPopup,
        Form::AccountSwitch,
        Form::InputCommandPrepare,
        Form::Create,
    ];
}

/// What the scope of an Extension's grant must cover for an intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeNeed<'a> {
    /// `intent.open-page`'s `targets` must include this target.
    Target(PageTarget),
    /// `sessions`: `viewed` covers it only when this is the session the
    /// widget's viewer shows; `any` covers any session of the tenant.
    Session(&'a ValidatedId),
    /// `commands` must include this command.
    Command(&'a str),
    /// Not offered to Extensions.
    NotOffered,
}

impl Intent {
    /// The intent's form.
    pub fn form(&self) -> Form {
        match self {
            Self::OpenPage { .. } => Form::OpenPage,
            Self::SessionPopup { .. } => Form::SessionOpenPopup,
            Self::AccountSwitch { .. } => Form::AccountSwitch,
            Self::InputCommandPrepare { .. } => Form::InputCommandPrepare,
            Self::Create { .. } => Form::Create,
        }
    }

    /// What an Extension's grant for [`Self::form`] must cover.
    pub fn scope_need(&self) -> ScopeNeed<'_> {
        match self {
            Self::OpenPage { page, .. } => ScopeNeed::Target(page.target()),
            Self::SessionPopup { session, .. } | Self::AccountSwitch { session, .. } => {
                ScopeNeed::Session(session)
            }
            Self::InputCommandPrepare { command, .. } => ScopeNeed::Command(command),
            Self::Create { .. } => ScopeNeed::NotOffered,
        }
    }

    /// The validated ids the audit log may name (`specs/Intents.md` §
    /// Deciding, "Audit"): never a token, a hint, a prepared text or a spec.
    pub fn audit_ids(&self) -> Vec<(&'static str, &str)> {
        match self {
            Self::OpenPage { page, .. } => match page {
                OpenPage::Task { id, feedback, .. } => {
                    let mut ids = vec![("task", id.as_str())];
                    if let Some(fid) = feedback {
                        ids.push(("feedback", fid.as_str()));
                    }
                    ids
                }
                OpenPage::Shared { session, .. } => vec![("session", session.as_str())],
                OpenPage::Portal { page } => vec![("page", page)],
            },
            Self::SessionPopup { session, popup } => {
                vec![("session", session.as_str()), ("popup", popup.as_str())]
            }
            Self::AccountSwitch { session, to } => {
                let mut ids = vec![("session", session.as_str())];
                if let Some(to) = to {
                    ids.push(("to", to.as_str()));
                }
                ids
            }
            Self::InputCommandPrepare { command, .. } => vec![("command", command.as_str())],
            Self::Create { .. } => Vec::new(),
        }
    }
}
