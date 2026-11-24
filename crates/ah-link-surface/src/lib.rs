// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The surface decision of `agent-harbor://` links (AUL-AREQ2, decisions L1-L4).
//!
//! This is the Rust mirror of the decision made by the Electron parser
//! (`electron-app/src/main/protocol-handler.ts`). The two must not drift, so the
//! table and the decision are checked against one fixture table,
//! `tests/fixtures/surface-links.json`, which both sides read.
//!
//! The mirror covers what decides *where* a link opens: the `surface`
//! parameter, the contradiction with `tui=1`, the default surface (L2), the
//! portal page table, and the fall-back notice (L4). It does not parse the URL;
//! the caller has already read the target, the page and the query.
//!
//! Spec: `specs/Handling-AH-URL-Scheme.md`, "Allow-list per surface" and "The
//! primary dashboard".

/// The surface a link opens in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// The Electron app (or the WebUI it shows). The default (L2).
    App,
    /// The TUI dashboard, through the primary dashboard (M11).
    Tui,
}

impl Surface {
    /// The spelling of the `surface` parameter.
    pub fn as_str(self) -> &'static str {
        match self {
            Surface::App => "app",
            Surface::Tui => "tui",
        }
    }
}

/// One portal page a link may open. The table is the only source of portal
/// routes; a link contributes a page name that is looked up here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortalPage {
    /// The name in `agent-harbor://portal/<page>`.
    pub page: &'static str,
    /// The WebUI route. Always starts with `/portal/`.
    pub route: &'static str,
    /// Whether the TUI dashboard shows this page. The limits page does (AL43's
    /// page, opened in the dashboard by an M11 `OpenTarget`).
    pub tui: bool,
}

/// The portal pages a link may open. Kept equal to `PORTAL_PAGES` in the
/// Electron parser; the parity tests fail when they differ.
pub const PORTAL_PAGES: &[PortalPage] = &[PortalPage {
    page: "account-limits",
    route: "/portal/account-limits",
    tui: true,
}];

/// Looks a page up by exact name. Names such as `constructor` never resolve.
pub fn portal_page(name: &str) -> Option<&'static PortalPage> {
    PORTAL_PAGES.iter().find(|entry| entry.page == name)
}

/// The kind of target a link names, as far as the surface decision cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    /// `task/<id>`.
    Task,
    /// `shared/<id>`.
    Shared,
    /// `portal/<page>`, including the `account-limits` alias.
    Portal,
}

/// The inputs of the surface decision, as the link states them.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceRequest<'a> {
    /// The kind of target.
    pub target: TargetKind,
    /// The portal page name, for a portal target.
    pub page: Option<&'a str>,
    /// Whether the link carries `tui=1` (the app opens and starts a follow view).
    pub launch_tui: bool,
    /// The raw values of every `surface` parameter the link carries, in order.
    /// Empty when the link names none.
    pub surface_values: &'a [&'a str],
    /// The surface used when the link names none (decision L2).
    pub default_surface: Surface,
    /// Whether a primary dashboard can show this target (the caller asks the
    /// dashboard registry). For a portal page the table's `tui` flag also applies.
    pub tui_available: bool,
}

/// A fail-soft notice: the link opens, but not where it asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// The TUI was asked for and cannot show the target; it opened in the app.
    TuiUnavailable,
}

impl Notice {
    /// The stable code, the same string the Electron `LinkNotice.code` carries.
    pub fn code(self) -> &'static str {
        match self {
            Notice::TuiUnavailable => "tui-unavailable",
        }
    }
}

/// The result of a surface decision that opens the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// The surface the link opens in.
    pub surface: Surface,
    /// Set when the link asked for another surface and opened in `surface`.
    pub notice: Option<Notice>,
}

/// Why a link is refused. Nothing is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A portal page that is not in the table. Checked before the surface.
    UnknownPage,
    /// A `surface` value other than `app` or `tui`, or a repeated `surface`.
    InvalidSurface,
    /// `surface=tui` together with `tui=1`.
    SurfaceContradiction,
}

impl Refusal {
    /// The stable code, the same string the Electron `LinkRefusalCode` carries.
    pub fn code(self) -> &'static str {
        match self {
            Refusal::UnknownPage => "unknown-page",
            Refusal::InvalidSurface => "invalid-surface",
            Refusal::SurfaceContradiction => "surface-contradiction",
        }
    }
}

/// Decides the surface of a link, or refuses it.
///
/// The order matches the Electron parser: a portal page is looked up first
/// (and refused when unknown), then the `surface` parameter is read, then the
/// `tui=1` contradiction is checked, and only then the surface is resolved.
/// A task link with `tui=1` always opens the app (`tui=1` keeps its meaning).
pub fn decide(request: &SurfaceRequest<'_>) -> Result<Decision, Refusal> {
    let mut tui_available = request.tui_available;
    if request.target == TargetKind::Portal {
        let entry = request.page.and_then(portal_page).ok_or(Refusal::UnknownPage)?;
        tui_available = tui_available && entry.tui;
    }

    let requested = match request.surface_values {
        [] => None,
        [only] => match *only {
            "app" => Some(Surface::App),
            "tui" => Some(Surface::Tui),
            _ => return Err(Refusal::InvalidSurface),
        },
        _ => return Err(Refusal::InvalidSurface),
    };

    if request.launch_tui && requested == Some(Surface::Tui) {
        return Err(Refusal::SurfaceContradiction);
    }
    if request.target == TargetKind::Task && request.launch_tui {
        return Ok(Decision {
            surface: Surface::App,
            notice: None,
        });
    }

    Ok(resolve(requested, request.default_surface, tui_available))
}

/// Resolves the surface a link opens in (decisions L2 and L4). A TUI request
/// falls back to the app, with a notice, when the TUI cannot show the target.
fn resolve(requested: Option<Surface>, default_surface: Surface, tui_available: bool) -> Decision {
    match requested.unwrap_or(default_surface) {
        Surface::App => Decision {
            surface: Surface::App,
            notice: None,
        },
        Surface::Tui if tui_available => Decision {
            surface: Surface::Tui,
            notice: None,
        },
        Surface::Tui => Decision {
            surface: Surface::App,
            notice: Some(Notice::TuiUnavailable),
        },
    }
}
