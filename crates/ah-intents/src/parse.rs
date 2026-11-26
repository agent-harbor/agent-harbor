// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parsing an `agent-harbor://` URL into a typed [`Intent`].
//!
//! The parser works on the link's raw text, before any normalisation, so a
//! `..` segment is refused as such instead of being resolved to another path
//! (the same rule the Electron parser applies to portal links,
//! `electron-app/src/main/protocol-handler.ts`). Every form takes a closed set
//! of query parameters; any other parameter, a repeated one, an empty query or
//! a fragment is refused, so no parameter can set or widen the intent's origin
//! (`specs/Intents.md` § Origins, "Stated, never read").
//!
//! The forms and their validation: `specs/Handling-AH-URL-Scheme.md` § URL
//! Forms and Validation, and `specs/Intents.md` § The first intent forms.

use std::fmt;

use crate::intent::{
    EditorRequest, Intent, LinkSurface, OpenPage, PromptSurface, SessionPopup, ValidatedId,
};

/// The scheme every intent URL uses (compared without regard to case).
pub const SCHEME: &str = "agent-harbor";

/// The longest URL the parser reads, in bytes. A `create?spec=` payload may
/// be up to 256 KiB after decoding; percent-encoding at most triples it.
pub const MAX_URL_BYTES: usize = 3 * MAX_SPEC_BYTES + 1024;

/// The largest `create?spec=` payload, in bytes after decoding.
pub const MAX_SPEC_BYTES: usize = 256 * 1024;

/// The longest `input-command/prepare` text, in bytes after decoding.
pub const MAX_PREPARED_TEXT_BYTES: usize = 512;

/// Why a URL is not an intent. The codes are the Electron parser's
/// `LinkRefusalCode`s, plus the ones the new forms need.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParseRefusal {
    /// Not a well-formed `agent-harbor://` URL: scheme, port, credentials,
    /// size, or undecodable escapes.
    Malformed,
    /// The host is not a form this layer knows.
    UnknownCommand,
    /// A form with no id where it needs one.
    MissingId,
    /// An id that fails its allow-list after decoding.
    InvalidId,
    /// A path segment the form does not take.
    ExtraSegments,
    /// A query parameter the form does not take, a repeated one, or an empty
    /// query.
    QueryNotAllowed,
    /// A `#fragment`.
    FragmentNotAllowed,
    /// An empty or dot segment, a backslash, whitespace or a control character.
    RedirectShape,
    /// A portal page name that is not in the page table.
    UnknownPage,
    /// A portal page name of the wrong shape.
    MalformedPage,
    /// A `surface` other than the form's values.
    InvalidSurface,
    /// `surface=tui` together with `tui=1`.
    SurfaceContradiction,
    /// An `ide` other than `vscode`, `cursor`, `windsurf` or `ask`.
    InvalidEditor,
    /// A required parameter is absent.
    MissingParameter,
    /// A parameter whose value fails its rule.
    InvalidParameter,
    /// A session popup other than `cost`, `context`, `account`, `version`.
    UnknownPopup,
}

impl ParseRefusal {
    /// The code's spelling, as logs and notifications name it.
    pub fn code(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::UnknownCommand => "unknown-command",
            Self::MissingId => "missing-id",
            Self::InvalidId => "invalid-id",
            Self::ExtraSegments => "extra-segments",
            Self::QueryNotAllowed => "query-not-allowed",
            Self::FragmentNotAllowed => "fragment-not-allowed",
            Self::RedirectShape => "redirect-shape",
            Self::UnknownPage => "unknown-page",
            Self::MalformedPage => "malformed-page",
            Self::InvalidSurface => "invalid-surface",
            Self::SurfaceContradiction => "surface-contradiction",
            Self::InvalidEditor => "invalid-editor",
            Self::MissingParameter => "missing-parameter",
            Self::InvalidParameter => "invalid-parameter",
            Self::UnknownPopup => "unknown-popup",
        }
    }
}

impl fmt::Display for ParseRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for ParseRefusal {}

/// Parse `url` into an [`Intent`], or say why it is not one.
pub fn parse_intent(url: &str) -> Result<Intent, ParseRefusal> {
    let url = url.trim();
    if url.is_empty() || url.len() > MAX_URL_BYTES {
        return Err(ParseRefusal::Malformed);
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(ParseRefusal::Malformed);
    };
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return Err(ParseRefusal::Malformed);
    }
    if rest.contains('\\') || rest.chars().any(is_control_or_space) {
        return Err(ParseRefusal::RedirectShape);
    }
    if rest.contains('#') {
        return Err(ParseRefusal::FragmentNotAllowed);
    }
    let host_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (host, after_host) = rest.split_at(host_end);
    if host.contains([':', '@']) {
        return Err(ParseRefusal::Malformed);
    }
    let (path, query) = match after_host.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (after_host, None),
    };
    let segments = split_path(path)?;
    let params = Params::parse(query)?;
    match host {
        "task" => parse_task(&segments, params),
        "shared" => parse_shared(&segments, params),
        "account-limits" => parse_account_limits(&segments, params),
        "portal" => parse_portal(&segments, params),
        "session" => parse_session(&segments, params),
        "account" => parse_account(&segments, params),
        "input-command" => parse_input_command(&segments, params),
        "create" => parse_create(&segments, params),
        _ => Err(ParseRefusal::UnknownCommand),
    }
}

/// Whether `ch` is whitespace or a control character.
fn is_control_or_space(ch: char) -> bool {
    ch.is_whitespace() || ch.is_control()
}

/// The decoded path segments. One trailing `/` is allowed; an empty segment,
/// a dot segment or an undecodable escape is refused.
fn split_path(path: &str) -> Result<Vec<String>, ParseRefusal> {
    let body = path.strip_prefix('/').unwrap_or(path);
    let body = body.strip_suffix('/').unwrap_or(body);
    if body.is_empty() {
        return Ok(Vec::new());
    }
    body.split('/')
        .map(|segment| {
            if segment.is_empty() {
                return Err(ParseRefusal::RedirectShape);
            }
            let decoded = percent_decode(segment, false).ok_or(ParseRefusal::Malformed)?;
            if decoded == "." || decoded == ".." {
                return Err(ParseRefusal::RedirectShape);
            }
            Ok(decoded)
        })
        .collect()
}

/// Decode `%XX` escapes exactly once (and `+` as a space in a query value,
/// as `URLSearchParams` does). `None` for a malformed escape or a result that
/// is not UTF-8.
fn percent_decode(text: &str, plus_is_space: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                // Exactly two hex digits: `from_str_radix` alone would also
                // take a sign (`%+5`), which the Electron mirror refuses.
                let hex = bytes.get(i + 1..i + 3)?;
                if !hex.iter().all(u8::is_ascii_hexdigit) {
                    return None;
                }
                let hex = std::str::from_utf8(hex).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// A link's query parameters, decoded, each named at most once.
struct Params(Vec<(String, String)>);

impl Params {
    fn parse(query: Option<&str>) -> Result<Self, ParseRefusal> {
        let Some(query) = query else {
            return Ok(Self(Vec::new()));
        };
        if query.is_empty() {
            return Err(ParseRefusal::QueryNotAllowed);
        }
        let mut pairs: Vec<(String, String)> = Vec::new();
        for pair in query.split('&') {
            if pair.is_empty() {
                return Err(ParseRefusal::QueryNotAllowed);
            }
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = percent_decode(key, true).ok_or(ParseRefusal::Malformed)?;
            let value = percent_decode(value, true).ok_or(ParseRefusal::Malformed)?;
            if pairs.iter().any(|(seen, _)| *seen == key) {
                return Err(ParseRefusal::QueryNotAllowed);
            }
            pairs.push((key, value));
        }
        Ok(Self(pairs))
    }

    /// Refuse any parameter not in `allowed`.
    fn only(&self, allowed: &[&str]) -> Result<(), ParseRefusal> {
        if self.0.iter().all(|(key, _)| allowed.contains(&key.as_str())) {
            Ok(())
        } else {
            Err(ParseRefusal::QueryNotAllowed)
        }
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// The parameter, or [`ParseRefusal::MissingParameter`] when it is absent
    /// or empty.
    fn required(&self, key: &str) -> Result<&str, ParseRefusal> {
        match self.get(key) {
            Some(value) if !value.is_empty() => Ok(value),
            _ => Err(ParseRefusal::MissingParameter),
        }
    }

    /// The `surface` parameter of the forms that open a page.
    fn link_surface(&self) -> Result<Option<LinkSurface>, ParseRefusal> {
        match self.get("surface") {
            None => Ok(None),
            Some("app") => Ok(Some(LinkSurface::App)),
            Some("tui") => Ok(Some(LinkSurface::Tui)),
            Some(_) => Err(ParseRefusal::InvalidSurface),
        }
    }
}

/// The single id segment of `task/<id>` and `shared/<id>`.
fn one_id_segment(segments: &[String]) -> Result<&str, ParseRefusal> {
    match segments {
        [] => Err(ParseRefusal::MissingId),
        [id] => Ok(id),
        _ => Err(ParseRefusal::ExtraSegments),
    }
}

/// `task/<id>[?tui=1|feedback=<fid>|ide=<editor>&…|surface=]`.
fn parse_task(segments: &[String], params: Params) -> Result<Intent, ParseRefusal> {
    params.only(&[
        "tui",
        "feedback",
        "ide",
        "session",
        "workspace",
        "host",
        "container",
        "devcontainerWorkspace",
        "surface",
    ])?;
    let id = ValidatedId::task_route(one_id_segment(segments)?).ok_or(ParseRefusal::InvalidId)?;
    let launch_tui = matches!(params.get("tui"), Some("1" | "true"));
    let feedback = match params.get("feedback") {
        None => None,
        Some(fid) => Some(ValidatedId::feedback(fid).ok_or(ParseRefusal::InvalidId)?),
    };
    let editor = match params.get("ide") {
        None => None,
        Some(ide) => {
            let ide = EditorRequest::from_wire(ide).ok_or(ParseRefusal::InvalidEditor)?;
            // The editor parameters other than `ide` are carried to the
            // editor opener unchanged, as the Electron parser carries them;
            // they are paths and hosts the opener validates, never ids.
            let passthrough = params
                .0
                .iter()
                .filter(|(key, _)| {
                    matches!(
                        key.as_str(),
                        "session" | "workspace" | "host" | "container" | "devcontainerWorkspace"
                    )
                })
                .cloned()
                .collect();
            Some((ide, passthrough))
        }
    };
    let surface = params.link_surface()?;
    if launch_tui && surface == Some(LinkSurface::Tui) {
        return Err(ParseRefusal::SurfaceContradiction);
    }
    Ok(Intent::OpenPage {
        page: OpenPage::Task {
            id,
            feedback,
            launch_tui,
            editor,
        },
        surface,
    })
}

/// `shared/<session_id>?st=<token>[&host=<origin>][&owner=…][&scope=…][&surface=]`.
fn parse_shared(segments: &[String], params: Params) -> Result<Intent, ParseRefusal> {
    params.only(&["st", "host", "owner", "scope", "surface"])?;
    let session = ValidatedId::session(one_id_segment(segments)?).ok_or(ParseRefusal::InvalidId)?;
    // The token is opaque and passed through unchanged; a missing one is
    // tolerated (the viewer shows a not-authorized banner).
    let token = params.get("st").filter(|t| !t.is_empty()).map(str::to_string);
    let host = match params.get("host") {
        None => None,
        Some(origin) if is_absolute_origin(origin) => Some(origin.to_string()),
        Some(_) => return Err(ParseRefusal::InvalidParameter),
    };
    let surface = params.link_surface()?;
    Ok(Intent::OpenPage {
        page: OpenPage::Shared {
            session,
            token,
            host,
            // Hints for the viewer's banner only: they never decide whether
            // a join asks (`specs/Intents.md` § Joining a shared session to
            // drive it).
            owner_hint: params.get("owner").filter(|v| !v.is_empty()).map(str::to_string),
            scope_hint: params.get("scope").filter(|v| !v.is_empty()).map(str::to_string),
        },
        surface,
    })
}

/// An `http` or `https` origin: scheme, host and optional port, no path,
/// query, credentials or fragment.
fn is_absolute_origin(origin: &str) -> bool {
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "http" | "https") {
        return false;
    }
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    !authority.is_empty()
        && authority
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
}

/// `account-limits`: no path, and only `surface`.
fn parse_account_limits(segments: &[String], params: Params) -> Result<Intent, ParseRefusal> {
    if !segments.is_empty() {
        return Err(ParseRefusal::ExtraSegments);
    }
    params.only(&["surface"])?;
    Ok(Intent::OpenPage {
        page: OpenPage::Portal {
            page: "account-limits",
        },
        surface: params.link_surface()?,
    })
}

/// `portal/<page>`, a page from `ah_link_surface::PORTAL_PAGES`.
fn parse_portal(segments: &[String], params: Params) -> Result<Intent, ParseRefusal> {
    let name = match segments {
        [] => return Err(ParseRefusal::MalformedPage),
        [name] => name,
        _ => return Err(ParseRefusal::ExtraSegments),
    };
    let well_formed = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !well_formed {
        return Err(if name.contains([':', '@', '/', '?']) {
            ParseRefusal::RedirectShape
        } else {
            ParseRefusal::MalformedPage
        });
    }
    let page = ah_link_surface::portal_page(name).ok_or(ParseRefusal::UnknownPage)?;
    params.only(&["surface"])?;
    Ok(Intent::OpenPage {
        page: OpenPage::Portal { page: page.page },
        surface: params.link_surface()?,
    })
}

/// `session/<id>/popup/<popup>`.
fn parse_session(segments: &[String], params: Params) -> Result<Intent, ParseRefusal> {
    params.only(&[])?;
    let (id, popup) = match segments {
        [] => return Err(ParseRefusal::MissingId),
        [id, kind, popup] if kind == "popup" => (id, popup),
        [_, kind, ..] if kind != "popup" => return Err(ParseRefusal::ExtraSegments),
        [_, _, _, ..] => return Err(ParseRefusal::ExtraSegments),
        _ => return Err(ParseRefusal::MissingParameter),
    };
    let session = ValidatedId::session(id).ok_or(ParseRefusal::InvalidId)?;
    let popup = SessionPopup::from_wire(popup).ok_or(ParseRefusal::UnknownPopup)?;
    Ok(Intent::SessionPopup { session, popup })
}

/// `account/switch?session=<id>[&to=<account-id>]`.
fn parse_account(segments: &[String], params: Params) -> Result<Intent, ParseRefusal> {
    match segments {
        [action] if action == "switch" => {}
        [] => return Err(ParseRefusal::MissingParameter),
        _ => return Err(ParseRefusal::ExtraSegments),
    }
    params.only(&["session", "to"])?;
    let session =
        ValidatedId::session(params.required("session")?).ok_or(ParseRefusal::InvalidId)?;
    let to = match params.get("to") {
        None => None,
        Some(account) => Some(ValidatedId::account(account).ok_or(ParseRefusal::InvalidId)?),
    };
    Ok(Intent::AccountSwitch { session, to })
}

/// `input-command/prepare?surface=launcher|palette&text=<text>`.
fn parse_input_command(segments: &[String], params: Params) -> Result<Intent, ParseRefusal> {
    match segments {
        [action] if action == "prepare" => {}
        [] => return Err(ParseRefusal::MissingParameter),
        _ => return Err(ParseRefusal::ExtraSegments),
    }
    params.only(&["surface", "text"])?;
    let surface = match params.required("surface")? {
        "launcher" => PromptSurface::Launcher,
        "palette" => PromptSurface::Palette,
        _ => return Err(ParseRefusal::InvalidSurface),
    };
    let text = params.required("text")?;
    let command = prepared_command_name(text).ok_or(ParseRefusal::InvalidParameter)?;
    Ok(Intent::InputCommandPrepare {
        surface,
        command: command.to_string(),
        text: text.to_string(),
    })
}

/// The command name a prepared text starts with, when the text is at most
/// [`MAX_PREPARED_TEXT_BYTES`], has no control characters, and starts with
/// `/` and a command id or alias (lowercase letters, digits and `-`,
/// `specs/Input-Commands.md` § "Names are unique") ended by a space or the
/// text's end.
fn prepared_command_name(text: &str) -> Option<&str> {
    if text.len() > MAX_PREPARED_TEXT_BYTES || text.chars().any(char::is_control) {
        return None;
    }
    let rest = text.strip_prefix('/')?;
    let name = rest.split(' ').next().unwrap_or("");
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    valid.then_some(name)
}

/// `create?spec=<payload>`: percent-encoded UTF-8 of at most 256 KiB.
fn parse_create(segments: &[String], params: Params) -> Result<Intent, ParseRefusal> {
    if !segments.is_empty() {
        return Err(ParseRefusal::ExtraSegments);
    }
    params.only(&["spec"])?;
    let spec = params.required("spec")?;
    if spec.len() > MAX_SPEC_BYTES {
        return Err(ParseRefusal::InvalidParameter);
    }
    Ok(Intent::Create {
        spec_bytes: spec.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding_is_exactly_once() {
        assert_eq!(percent_decode("a%252F", false).as_deref(), Some("a%2F"));
        assert_eq!(percent_decode("a%2", false), None);
        assert_eq!(percent_decode("a%zz", false), None);
        assert_eq!(percent_decode("a%+5", false), None);
        assert_eq!(percent_decode("a+b", true).as_deref(), Some("a b"));
        assert_eq!(percent_decode("a+b", false).as_deref(), Some("a+b"));
    }

    #[test]
    fn prepared_text_names_its_command() {
        assert_eq!(
            prepared_command_name("/search migration retry"),
            Some("search")
        );
        assert_eq!(prepared_command_name("/s"), Some("s"));
        assert_eq!(prepared_command_name("search"), None);
        assert_eq!(prepared_command_name("/Search x"), None);
        assert_eq!(prepared_command_name("/ x"), None);
        assert_eq!(prepared_command_name("/search\nrm"), None);
        assert_eq!(
            prepared_command_name(&format!("/s {}", "x".repeat(510))),
            None
        );
    }
}
