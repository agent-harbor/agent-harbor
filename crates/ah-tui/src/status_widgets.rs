// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer's host for the status row widgets Extensions
//! contribute (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ9, § Contributed
//! widgets): it keeps the [`ContributedWidgets`] the row draws, fed by the
//! plugin host ([`StatusWidgetFeed`]), and runs a widget's action when it is
//! clicked:
//!
//! - **panel**: the plugin's `panel` contribution opens as a popup above the
//!   widget, its ANSI frames composited into the popup's box through the
//!   Plugin Framework's compositor, and the host told the box
//!   (`contribution/resize`) so the plugin renders for it. `Esc` or a click
//!   outside closes it (§ Popups);
//! - **link**: the `http`/`https` URL opens in the platform's browser;
//! - **command**: an input command of the plugin. Input commands
//!   (`specs/Input-Commands.md`) are proposed and not implemented, so the
//!   viewer has none to run and the click does nothing (recorded in
//!   `issues/`).

use std::collections::HashMap;
use std::time::Instant;

use ah_plugin_protocol::slot::StatusWidgetAction;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Block, Borders, Clear};

use crate::theme::Theme;
use crate::view::plugin_feed::{StatusFeedEvent, StatusWidgetFeed};
use crate::view::status_bar::StatusTemplate;
use crate::view_model::contributed_widgets::ContributedWidgets;

/// The largest box a widget's panel popup takes, border included; it is
/// smaller on a smaller screen.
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

/// An open panel popup.
#[derive(Debug, Clone)]
struct PanelPopup {
    contribution_id: String,
    /// The widget's cells, which the popup expands upward from.
    anchor: Rect,
    /// Where the popup was last drawn, for clicks.
    rect: Option<Rect>,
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
    popup: Option<PanelPopup>,
    link_opener: LinkOpener,
}

impl Default for StatusWidgetHost {
    /// No plugin host: every contributed name is unknown.
    fn default() -> Self {
        Self {
            widgets: ContributedWidgets::default(),
            feed: None,
            panel_frames: HashMap::new(),
            popup: None,
            link_opener: Box::new(open_link_with_platform),
        }
    }
}

impl std::fmt::Debug for StatusWidgetHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusWidgetHost")
            .field("widgets", &self.widgets)
            .field("connected", &self.feed.is_some())
            .field("popup", &self.popup)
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
    /// `now`. Returns whether anything the viewer draws changed.
    pub fn pump(&mut self, now: Instant) -> bool {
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
                    changed |= self
                        .popup
                        .as_ref()
                        .is_some_and(|popup| popup.contribution_id == contribution_id);
                    self.panel_frames.insert(contribution_id, ansi);
                }
            }
        }
        changed
    }

    /// Run the action of the contributed widget at `index` among
    /// `template`'s contributed names, drawn at `anchor`.
    pub fn activate(
        &mut self,
        template: &StatusTemplate,
        index: usize,
        anchor: Rect,
    ) -> WidgetActionOutcome {
        let Some(name) = template.contributed_names().nth(index) else {
            return WidgetActionOutcome::Nothing;
        };
        match self.widgets.action(name).cloned() {
            Some(StatusWidgetAction::Panel(panel)) => {
                let Some(contribution_id) = ContributedWidgets::panel_contribution(name, &panel)
                else {
                    return WidgetActionOutcome::Nothing;
                };
                self.popup = Some(PanelPopup {
                    contribution_id: contribution_id.clone(),
                    anchor,
                    rect: None,
                });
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

    /// Whether a panel popup is open.
    pub fn popup_open(&self) -> bool {
        self.popup.is_some()
    }

    /// The open popup's contribution id.
    pub fn popup_contribution(&self) -> Option<&str> {
        self.popup.as_ref().map(|popup| popup.contribution_id.as_str())
    }

    /// Close the panel popup.
    pub fn close_popup(&mut self) {
        self.popup = None;
    }

    /// A click while the popup is open: outside it closes it; inside it does
    /// nothing else (the panel takes no input in a popup). Returns whether
    /// the popup took the click.
    pub fn click(&mut self, col: u16, row: u16) -> bool {
        let Some(popup) = &self.popup else {
            return false;
        };
        let inside = popup.rect.is_some_and(|r| {
            col >= r.x && col < r.x + r.width && row >= r.y && row < r.y + r.height
        });
        if !inside {
            self.popup = None;
        }
        true
    }

    /// Draw the open panel popup over `area` (the whole screen), expanding
    /// upward from its widget: the plugin's latest frame for the panel,
    /// composited into the popup's box, or an empty box until the first
    /// frame arrives. Tells the host the box the first time and whenever it
    /// changes.
    pub fn render_popup(&mut self, frame: &mut Frame<'_>, area: Rect, theme: &Theme) {
        let Some(popup) = &mut self.popup else {
            return;
        };
        let rect = panel_popup_rect(area, popup.anchor);
        if rect.width < 3 || rect.height < 3 {
            popup.rect = Some(rect);
            return;
        }
        let inner = Rect {
            x: rect.x + 1,
            y: rect.y + 1,
            width: rect.width - 2,
            height: rect.height - 2,
        };
        if popup.rect != Some(rect) {
            if let Some(feed) = &self.feed {
                feed.post_resize(&popup.contribution_id, inner.width, inner.height);
            }
        }
        popup.rect = Some(rect);
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border))
                .style(Style::default().bg(theme.bg)),
            rect,
        );
        if let Some(ansi) = self.panel_frames.get(&popup.contribution_id) {
            ah_plugin_protocol::compositor::composite_ansi_into_rect(
                ansi.as_bytes(),
                inner,
                frame.buffer_mut(),
                theme.bg,
            );
        }
    }

    /// The popup's last drawn rect.
    pub fn popup_rect(&self) -> Option<Rect> {
        self.popup.as_ref().and_then(|popup| popup.rect)
    }
}

/// The popup's box: at most [`PANEL_POPUP_MAX`], its bottom edge on the row
/// above the widget, its left edge at the widget's, moved left to stay on
/// screen.
pub fn panel_popup_rect(area: Rect, anchor: Rect) -> Rect {
    let width = PANEL_POPUP_MAX.0.min(area.width);
    let room_above = anchor.y.saturating_sub(area.y);
    let height = PANEL_POPUP_MAX.1.min(room_above);
    let x = anchor.x.min(area.x + area.width.saturating_sub(width)).max(area.x);
    Rect {
        x,
        y: anchor.y - height,
        width,
        height,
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
        let anchor = Rect::new(0, 9, 2, 1);

        assert_eq!(
            host.activate(&template, 0, anchor),
            WidgetActionOutcome::LinkOpened("https://ci.example/runs/42".to_string())
        );
        assert_eq!(
            host.activate(&template, 1, anchor),
            WidgetActionOutcome::CommandUnavailable("rerun".to_string())
        );
        assert!(!host.popup_open());

        host.widgets.apply_upsert(
            &upsert("ci", "link", "file:///etc/passwd"),
            start + std::time::Duration::from_millis(10),
        );
        assert_eq!(
            host.activate(&template, 0, anchor),
            WidgetActionOutcome::Nothing
        );
        assert_eq!(
            *opened.lock().unwrap(),
            ["https://ci.example/runs/42"],
            "only the https link reached the opener"
        );
    }

    #[test]
    fn the_popup_sits_above_its_widget_and_stays_on_screen() {
        let area = Rect::new(0, 0, 120, 40);
        let anchor = Rect::new(100, 39, 8, 1);
        assert_eq!(panel_popup_rect(area, anchor), Rect::new(60, 27, 60, 12));
        let small = Rect::new(0, 0, 40, 6);
        assert_eq!(
            panel_popup_rect(small, Rect::new(2, 5, 4, 1)),
            Rect::new(0, 0, 40, 5)
        );
    }
}
