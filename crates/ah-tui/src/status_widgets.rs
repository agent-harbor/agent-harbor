// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer's host for the status row widgets Extensions
//! contribute (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ9, § Contributed
//! widgets): it keeps the [`ContributedWidgets`] the row draws, fed by the
//! plugin host ([`StatusWidgetFeed`]), and runs a widget's action when it is
//! clicked:
//!
//! - **panel**: the plugin's `panel` contribution opens as a status-row popup
//!   above the widget (SVSB-AREQ11, the shared popup the viewer holds), titled
//!   with the panel's manifest title; its ANSI frames are composited into the
//!   popup's content box through the Plugin Framework's compositor, and the
//!   host is told the box (`contribution/resize`) so the plugin renders for
//!   it ([`StatusWidgetHost::panel_content`],
//!   [`StatusWidgetHost::draw_panel`]);
//! - **link**: the `http`/`https` URL opens in the platform's browser;
//! - **command**: an input command of the plugin. Input commands
//!   (`specs/Input-Commands.md`) are proposed and not implemented, so the
//!   viewer has none to run and the click does nothing (recorded in
//!   `issues/`).

use std::collections::HashMap;
use std::time::Instant;

use ah_plugin_protocol::slot::StatusWidgetAction;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::theme::Theme;
use crate::view::plugin_feed::{StatusFeedEvent, StatusWidgetFeed};
use crate::view::status_bar::StatusTemplate;
use crate::view::status_popup::{PopupBody, PopupContent, StatusPopup, StatusPopupKind};
use crate::view_model::contributed_widgets::ContributedWidgets;

/// The largest box a widget's panel popup takes, border included
/// (§ Contributed widgets); it is smaller on a smaller screen.
pub const PANEL_POPUP_MAX: (u16, u16) = (60, 12);

/// What a click on a contributed widget did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetActionOutcome {
    /// The plugin's panel opened as a popup (its contribution id).
    PanelOpened(String),
    /// The link was handed to the platform's opener.
    LinkOpened(String),
    /// An input command, which the viewer cannot run yet.
    CommandUnavailable(String),
    /// The widget is not shown, or has no action.
    Nothing,
}

/// Opens a link outside the viewer. The default is the platform's opener;
/// tests substitute one that records the link.
pub type LinkOpener = Box<dyn Fn(&str) -> std::io::Result<()> + Send>;

/// The contributed widgets of one session viewer and their actions.
pub struct StatusWidgetHost {
    widgets: ContributedWidgets,
    feed: Option<StatusWidgetFeed>,
    /// Each plugin panel's latest ANSI frame, by contribution id.
    panel_frames: HashMap<String, String>,
    /// The panel and the content box the host was last told of
    /// (`contribution/resize`), so it is told again only when it changes.
    told_box: Option<(String, u16, u16)>,
    link_opener: LinkOpener,
}

impl Default for StatusWidgetHost {
    /// No plugin host: every contributed name is unknown.
    fn default() -> Self {
        Self {
            widgets: ContributedWidgets::default(),
            feed: None,
            panel_frames: HashMap::new(),
            told_box: None,
            link_opener: Box::new(open_link_with_platform),
        }
    }
}

impl std::fmt::Debug for StatusWidgetHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusWidgetHost")
            .field("widgets", &self.widgets)
            .field("connected", &self.feed.is_some())
            .field("told_box", &self.told_box)
            .finish()
    }
}

impl StatusWidgetHost {
    /// The host the environment configures: fed by the plugin host when
    /// `experimental.plugins` is on and a host address is set
    /// ([`StatusWidgetFeed::from_env`]), else none.
    pub fn from_env() -> Self {
        match StatusWidgetFeed::from_env() {
            Some(feed) => Self::with_feed(feed),
            None => Self::default(),
        }
    }

    /// A host fed by `feed`.
    pub fn with_feed(feed: StatusWidgetFeed) -> Self {
        Self {
            widgets: ContributedWidgets::connected(),
            feed: Some(feed),
            ..Self::default()
        }
    }

    /// Open links with `opener` instead of the platform's.
    pub fn set_link_opener(&mut self, opener: LinkOpener) {
        self.link_opener = opener;
    }

    /// The widgets the row may show.
    pub fn widgets(&self) -> &ContributedWidgets {
        &self.widgets
    }

    /// Apply every message the feed received since the last call, as of
    /// `now`. Returns whether anything the viewer draws changed: the widgets,
    /// or a frame of `open_panel`, the panel whose popup is open.
    pub fn pump(&mut self, now: Instant, open_panel: Option<&str>) -> bool {
        let Some(feed) = &self.feed else {
            return false;
        };
        let mut changed = false;
        for event in feed.drain() {
            match event {
                StatusFeedEvent::HostState(state) => {
                    self.widgets.apply_host_state(&state);
                    changed = true;
                }
                StatusFeedEvent::SlotUpsert(params) => {
                    changed |= self.widgets.apply_upsert(&params, now);
                }
                StatusFeedEvent::PanelFrame {
                    contribution_id,
                    ansi,
                } => {
                    changed |= open_panel == Some(contribution_id.as_str());
                    self.panel_frames.insert(contribution_id, ansi);
                }
            }
        }
        changed
    }

    /// Run the action of the contributed widget at `index` among
    /// `template`'s contributed names. A panel action is handed back as
    /// [`WidgetActionOutcome::PanelOpened`], and the viewer opens its popup
    /// ([`Self::panel_popup`]).
    pub fn activate(&mut self, template: &StatusTemplate, index: usize) -> WidgetActionOutcome {
        let Some(name) = template.contributed_names().nth(index) else {
            return WidgetActionOutcome::Nothing;
        };
        match self.widgets.action(name).cloned() {
            Some(StatusWidgetAction::Panel(panel)) => {
                let Some(contribution_id) = ContributedWidgets::panel_contribution(name, &panel)
                else {
                    return WidgetActionOutcome::Nothing;
                };
                WidgetActionOutcome::PanelOpened(contribution_id)
            }
            Some(StatusWidgetAction::Link(href)) => {
                if let Err(error) = (self.link_opener)(&href) {
                    tracing::warn!(%error, "status row widget: opening its link failed");
                }
                WidgetActionOutcome::LinkOpened(href)
            }
            Some(StatusWidgetAction::Command(command)) => {
                WidgetActionOutcome::CommandUnavailable(command)
            }
            None => WidgetActionOutcome::Nothing,
        }
    }

    /// The panel popup of `contribution_id`, opened from the widget at
    /// `widget` among the template's contributed widgets (SVSB-AREQ11). The
    /// panel takes no input in a popup: it has no keys of its own.
    pub fn panel_popup(contribution_id: String, widget: usize) -> StatusPopup {
        StatusPopup::open(
            StatusPopupKind::Panel {
                contribution_id,
                widget,
            },
            &[],
        )
    }

    /// The panel popup's content (§ Contributed widgets): titled with the
    /// panel's `title` from its plugin's manifest (its id when it has none),
    /// at most [`PANEL_POPUP_MAX`] with its border, and a box the plugin
    /// renders the panel for, so it never scrolls.
    pub fn panel_content(&self, contribution_id: &str) -> PopupContent {
        PopupContent {
            title: self.widgets.panel_title(contribution_id),
            width: PANEL_POPUP_MAX.0,
            body: PopupBody::Canvas {
                rows: PANEL_POPUP_MAX.1.saturating_sub(2),
            },
        }
    }

    /// Draw the panel `contribution_id` into `body`, the content box the
    /// shared popup laid out for it this frame: the plugin's latest frame for
    /// the panel, composited into the box, or nothing until the first frame
    /// arrives. Tells the host the box the first time and whenever it
    /// changes.
    pub fn draw_panel(
        &mut self,
        contribution_id: &str,
        body: Rect,
        buffer: &mut Buffer,
        theme: &Theme,
    ) {
        let told = (contribution_id.to_string(), body.width, body.height);
        if self.told_box.as_ref() != Some(&told) {
            if let Some(feed) = &self.feed {
                feed.post_resize(contribution_id, body.width, body.height);
            }
            self.told_box = Some(told);
        }
        if let Some(ansi) = self.panel_frames.get(contribution_id) {
            ah_plugin_protocol::compositor::composite_ansi_into_rect(
                ansi.as_bytes(),
                body,
                buffer,
                theme.bg,
            );
        }
    }
}

/// Open `href` with the platform's opener, detached from the viewer's
/// terminal.
pub fn open_link_with_platform(href: &str) -> std::io::Result<()> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program)
        .arg(href)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_plugin_protocol::messages::{SlotAction, SlotForm, SlotUpsertParams};
    use ah_plugin_protocol::relay::{HostPlugin, HostStatePayload};
    use std::sync::{Arc, Mutex};

    /// A click runs the widget's declared action: a `link` is handed to the
    /// opener (a recorder here, so the test opens no browser), a `command`
    /// runs nothing, and a link of another scheme is no action at all. The
    /// widgets are applied to the real model as the feed would apply them.
    #[test]
    fn a_click_runs_the_link_action_and_refuses_other_schemes() {
        let opened = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut host = StatusWidgetHost::default();
        let record = Arc::clone(&opened);
        host.set_link_opener(Box::new(move |href| {
            record.lock().unwrap().push(href.to_string());
            Ok(())
        }));
        host.widgets = ContributedWidgets::connected();
        host.widgets.apply_host_state(&HostStatePayload {
            up: true,
            plugins: vec![HostPlugin {
                id: "ci-status".to_string(),
                status_bar_widgets: vec!["ci".to_string(), "run".to_string()],
                panel_titles: Default::default(),
            }],
        });
        let upsert = |slot: &str, kind: &str, target: &str| SlotUpsertParams {
            contribution_id: format!("ci-status:{slot}"),
            viewer: None,
            visible: true,
            forms: vec![SlotForm {
                text: "CI".to_string(),
                style: None,
                extra: Default::default(),
            }],
            action: Some(SlotAction {
                kind: kind.to_string(),
                panel: None,
                command: (kind == "command").then(|| target.to_string()),
                href: (kind == "link").then(|| target.to_string()),
                extra: Default::default(),
            }),
            extra: Default::default(),
        };
        let start = Instant::now();
        host.widgets
            .apply_upsert(&upsert("ci", "link", "https://ci.example/runs/42"), start);
        host.widgets.apply_upsert(&upsert("run", "command", "rerun"), start);
        let template = StatusTemplate::parse("{ci-status.ci} {ci-status.run}").unwrap();

        assert_eq!(
            host.activate(&template, 0),
            WidgetActionOutcome::LinkOpened("https://ci.example/runs/42".to_string())
        );
        assert_eq!(
            host.activate(&template, 1),
            WidgetActionOutcome::CommandUnavailable("rerun".to_string())
        );

        host.widgets.apply_upsert(
            &upsert("ci", "link", "file:///etc/passwd"),
            start + std::time::Duration::from_millis(10),
        );
        assert_eq!(host.activate(&template, 0), WidgetActionOutcome::Nothing);
        assert_eq!(
            *opened.lock().unwrap(),
            ["https://ci.example/runs/42"],
            "only the https link reached the opener"
        );
    }
}
