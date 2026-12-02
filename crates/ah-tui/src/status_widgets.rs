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
//!
//! It also tells each widget's plugin what this viewer shows (protocol 1.4,
//! `specs/Plugin-Framework.md` § Per-viewer slot content): when the viewer
//! starts showing a widget, and whenever the viewed session or the view
//! changes, it opens the widget's slot with the session's id and the view,
//! and it closes the slot when it stops showing the widget
//! ([`StatusWidgetHost::sync_viewer`]). The plugin may then address content
//! to this viewer alone.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Instant;

use ah_plugin_protocol::slot::StatusWidgetAction;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::theme::Theme;
use crate::view::plugin_feed::{StatusFeedEvent, StatusWidgetFeed};
use crate::view::status_bar::{StatusTemplate, StatusView};
use crate::view::status_popup::{PopupBody, PopupContent, StatusPopup, StatusPopupKind};
use crate::view_model::contributed_widgets::ContributedWidgets;
use crate::view_model::contributed_widgets::Known;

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
    /// The widget's intent was sent to the intents layer (its URL); the
    /// layer's answer arrives through the feed.
    IntentSent(String),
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
    /// The widgets this viewer told the host it shows, by slot contribution
    /// id (`<plugin-id>:<slot-id>`), with the session and view it named.
    opened: BTreeMap<String, (String, StatusView)>,
    link_opener: LinkOpener,
    /// The form of each intent sent and not answered yet, by the slot
    /// contribution id of its widget, so a refusal can name what was refused.
    pending_intents: HashMap<String, ah_intents::Form>,
    /// Notices for the status row, taken by [`Self::take_notices`].
    notices: Vec<String>,
    /// Granted intents of this viewer's own session, taken by
    /// [`Self::take_viewer_intents`] and applied by the session.
    viewer_intents: Vec<ah_core::dashboard_wire::ViewerIntent>,
}

impl Default for StatusWidgetHost {
    /// No plugin host: every contributed name is unknown.
    fn default() -> Self {
        Self {
            widgets: ContributedWidgets::default(),
            feed: None,
            panel_frames: HashMap::new(),
            told_box: None,
            opened: BTreeMap::new(),
            link_opener: Box::new(open_link_with_platform),
            pending_intents: HashMap::new(),
            notices: Vec::new(),
            viewer_intents: Vec::new(),
        }
    }
}

impl std::fmt::Debug for StatusWidgetHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusWidgetHost")
            .field("widgets", &self.widgets)
            .field("connected", &self.feed.is_some())
            .field("told_box", &self.told_box)
            .field("opened", &self.opened)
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
                StatusFeedEvent::ViewerIntent(intent) => {
                    self.viewer_intents.push(intent);
                    changed = true;
                }
                StatusFeedEvent::IntentResult {
                    contribution_id,
                    ok,
                    code,
                } => {
                    let form = self.pending_intents.remove(&contribution_id);
                    if let Some(notice) = intent_notice(&contribution_id, form, ok, code.as_deref())
                    {
                        self.notices.push(notice);
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// Tell the host which contributed widgets this viewer shows, and with
    /// which session and view (protocol 1.4): every widget `template` names
    /// that an enabled plugin declares is opened with `session` and `view`,
    /// on a row `width` columns wide, the first time and again when the
    /// session or the view changed; a widget it opened and no longer shows is
    /// closed. With no session to name (`None`) every widget is closed: the
    /// plugin is told nothing it cannot address. Without a feed it does
    /// nothing. Called each frame; it sends only what changed.
    pub fn sync_viewer(
        &mut self,
        session: Option<&str>,
        view: StatusView,
        template: &StatusTemplate,
        width: u16,
    ) {
        let Some(feed) = &self.feed else {
            return;
        };
        let wanted: BTreeSet<String> = match session {
            Some(_) => template
                .contributed_names()
                .filter(|name| self.widgets.knows(name) == Known::Yes)
                .filter_map(slot_contribution)
                .collect(),
            None => BTreeSet::new(),
        };
        self.opened.retain(|contribution_id, _| {
            let keep = wanted.contains(contribution_id);
            if !keep {
                feed.post_close(contribution_id);
            }
            keep
        });
        if let Some(session) = session {
            for contribution_id in wanted {
                let told = (session.to_string(), view);
                if self.opened.get(&contribution_id) != Some(&told) {
                    feed.post_open(&contribution_id, session, view.wire_name(), width);
                    self.opened.insert(contribution_id, told);
                }
            }
        }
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
            Some(StatusWidgetAction::Intent(url)) => {
                // The viewer takes the action only when the URL is one of the
                // intent forms (`specs/Intents.md` § A status row widget's
                // `intent` action); the layer, not the viewer, decides it.
                let (Ok(intent), Some(feed), Some(contribution_id)) = (
                    ah_intents::parse_intent(&url),
                    self.feed.as_ref(),
                    slot_contribution(name),
                ) else {
                    return WidgetActionOutcome::Nothing;
                };
                feed.post_intent(&contribution_id, &url);
                self.pending_intents.insert(contribution_id, intent.form());
                WidgetActionOutcome::IntentSent(url)
            }
            None => WidgetActionOutcome::Nothing,
        }
    }

    /// The notices the row should show since the last call (an intent a
    /// widget's Extension may not send), for the viewer to announce in the
    /// relay notice's place.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// The granted intents of this viewer's own session received since the
    /// last call, in the order they arrived.
    pub fn take_viewer_intents(&mut self) -> Vec<ah_core::dashboard_wire::ViewerIntent> {
        std::mem::take(&mut self.viewer_intents)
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

/// The slot contribution id (`<plugin-id>:<slot-id>`) of a template's
/// contributed widget name (`<plugin-id>.<widget-id>`).
/// The notice of an intent's answer: for a refusal for a missing grant,
/// `<plugin-id>: not allowed to <what the form does>` (INT-AREQ7); nothing
/// for an intent that ran or another refusal, which the log records.
fn intent_notice(
    contribution_id: &str,
    form: Option<ah_intents::Form>,
    ok: bool,
    code: Option<&str>,
) -> Option<String> {
    let plugin = contribution_id.split(':').next().unwrap_or(contribution_id);
    if ok {
        return None;
    }
    if code != Some("not-granted") {
        tracing::info!(plugin, code, "status row widget: its intent was not run");
        return None;
    }
    let what = match form? {
        ah_intents::Form::OpenPage => "open that page",
        ah_intents::Form::SessionOpenPopup => "open a session popup",
        ah_intents::Form::AccountSwitch => "switch a session's account",
        ah_intents::Form::InputCommandPrepare => "prepare an input command",
        ah_intents::Form::Create => "create a task",
    };
    Some(format!("{plugin}: not allowed to {what}"))
}

fn slot_contribution(name: &str) -> Option<String> {
    let (plugin, widget) = name.rsplit_once('.')?;
    Some(format!("{plugin}:{widget}"))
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
                url: None,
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
