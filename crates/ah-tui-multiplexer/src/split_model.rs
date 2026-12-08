// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A model of how the outer multiplexers split, focus and mark panes, for
//! the unit tests of the viewer's split routine
//! ([`crate::view_placement::split_beside_viewer`]) and of the workspace
//! tools placed through it.
//!
//! Why a model and not the real backends: these tests pin the routine's
//! decisions (which pane it plans to split, whether it focuses it first,
//! which markers the panes keep) for each backend's split and marker
//! semantics at once, on every host, and read back which pane each split
//! really divided, which no backend reports. The model holds exactly those
//! semantics, as `crates/ah-mux` implements them and
//! `specs/Clickable-Identifiers.md` § Split routine describes them:
//!
//! - **tmux** splits the target pane and keeps one hidden option per marker
//!   key;
//! - **zellij** splits the pane its user's client has focused whatever the
//!   target (`zellij run`), `focus_pane` moves that focus, and a pane keeps
//!   all its markers in its one visible name;
//! - **GNU screen** splits the focused region whatever the target, cannot
//!   move the focus to a given region (its `focus_pane` selects a window into
//!   the focused region, which would replace what it shows), and a window
//!   keeps all its markers in its title; so it cannot split a chosen pane,
//!   and the routine does not split it at all.
//!
//! A zellij model can also stand for a `zellij run` that opens no pane (a
//! loaded machine: `run` prints no id and the listing gains no pane,
//! [`SplitModel::run_opens_no_pane`]); its answer is then the zellij
//! adapter's own (`ah_mux::zellij::pane_opened_by_run`).
//!
//! The visible-name encoding is the production one
//! ([`ah_mux_core::merge_pane_marker_name`],
//! [`ah_mux_core::pane_marker_name_carries`]), so a regression there shows
//! here too. The real backends are exercised by
//! `crates/ah-cli/tests/split_routine_zellij.rs` (zellij, from inside a pane),
//! `crates/ah-tui/tests/workspace_tools_screen.rs` (GNU screen) and
//! `crates/ah-cli/tests/workspace_tools_e2e.rs` (tmux).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, TaggedPane, WindowId,
    WindowOptions, merge_pane_marker_name, pane_marker_name_carries,
};

/// Which backend's semantics the model follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Backend {
    Tmux,
    Zellij,
    Screen,
}

/// One thing the routine asked of the multiplexer, as it happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Op {
    /// `focus_pane(pane)`.
    Focus(PaneId),
    /// `split_pane`: the pane really divided (the target on tmux, the
    /// focused pane elsewhere) and the new pane.
    Split { divided: PaneId, new: PaneId },
    /// `tag_pane(pane, key, value)`.
    Tag(PaneId, String),
}

/// The modelled multiplexer: one window holding the anchor (the viewer's
/// pane) and the panes split from it.
pub(crate) struct SplitModel {
    backend: Backend,
    anchor: PaneId,
    created: RefCell<u32>,
    focused: RefCell<PaneId>,
    /// tmux: one option per (pane, key).
    options: RefCell<BTreeMap<(PaneId, String), String>>,
    /// zellij and GNU screen: each pane's one visible name.
    names: RefCell<BTreeMap<PaneId, String>>,
    /// Every pane, in creation order (the anchor first).
    panes: RefCell<Vec<PaneId>>,
    pub(crate) ops: RefCell<Vec<Op>>,
    /// zellij: `run` opens no pane ([`SplitModel::run_opens_no_pane`]).
    #[cfg_attr(not(feature = "zellij"), allow(dead_code))]
    no_pane: Cell<bool>,
}

impl SplitModel {
    /// A window holding only the anchor, which has the focus.
    pub(crate) fn new(backend: Backend) -> Self {
        let anchor = Self::pane_id(backend, 0);
        Self {
            backend,
            anchor: anchor.clone(),
            created: RefCell::new(0),
            focused: RefCell::new(anchor.clone()),
            options: RefCell::default(),
            names: RefCell::default(),
            panes: RefCell::new(vec![anchor]),
            ops: RefCell::default(),
            no_pane: Cell::new(false),
        }
    }

    /// From now on, `zellij run` opens no pane: it prints no pane id and the
    /// session's listing gains none (seen under heavy load). `split_pane`
    /// then answers what the zellij adapter answers for that
    /// (`ah_mux::zellij::pane_opened_by_run`).
    #[cfg(feature = "zellij")]
    pub(crate) fn run_opens_no_pane(&self) {
        assert_eq!(
            self.backend,
            Backend::Zellij,
            "only zellij's run is modelled"
        );
        self.no_pane.set(true);
    }

    /// Each backend's own pane-id form, so the routine's ordering of ids is
    /// exercised too.
    fn pane_id(backend: Backend, n: u32) -> PaneId {
        match backend {
            Backend::Tmux => format!("%{n}"),
            Backend::Zellij => format!("zs.terminal_{n}"),
            Backend::Screen => n.to_string(),
        }
    }

    pub(crate) fn anchor(&self) -> &PaneId {
        &self.anchor
    }

    /// The user goes back to the viewer, as before pressing a tool's key.
    pub(crate) fn user_focuses_the_anchor(&self) {
        *self.focused.borrow_mut() = self.anchor.clone();
    }

    /// The panes each split really divided, in order.
    pub(crate) fn divided(&self) -> Vec<PaneId> {
        self.ops
            .borrow()
            .iter()
            .filter_map(|op| match op {
                Op::Split { divided, .. } => Some(divided.clone()),
                _ => None,
            })
            .collect()
    }

    /// How often `focus_pane` was called.
    pub(crate) fn focus_calls(&self) -> usize {
        self.ops.borrow().iter().filter(|op| matches!(op, Op::Focus(_))).count()
    }

    /// The pane's visible name (zellij, GNU screen).
    pub(crate) fn name_of(&self, pane: &str) -> Option<String> {
        self.names.borrow().get(pane).cloned()
    }
}

impl Multiplexer for SplitModel {
    fn id(&self) -> &'static str {
        // Not "tmux": the routine reads `$TMUX_PANE` for tmux's anchor, and
        // these tests take the anchor from `current_pane` instead.
        match self.backend {
            Backend::Tmux => "tmux-model",
            Backend::Zellij => "zellij",
            Backend::Screen => "screen",
        }
    }
    fn is_available(&self) -> bool {
        true
    }
    fn version(&self) -> Option<String> {
        None
    }
    fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, MuxError> {
        Err(MuxError::NotAvailable("split-model"))
    }
    fn split_pane(
        &self,
        _window: Option<&WindowId>,
        target: Option<&PaneId>,
        _dir: SplitDirection,
        _percent: Option<u8>,
        _opts: &CommandOptions,
        _initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        #[cfg(feature = "zellij")]
        if self.no_pane.get() {
            return ah_mux::zellij::pane_opened_by_run(Some("zs"), "", || {
                ah_mux::zellij::ZellijNewPane::NoneListed
            });
        }
        let divided = match (self.backend, target) {
            (Backend::Tmux, Some(target)) => target.clone(),
            _ => self.focused.borrow().clone(),
        };
        let new = {
            let mut created = self.created.borrow_mut();
            *created += 1;
            Self::pane_id(self.backend, *created)
        };
        self.panes.borrow_mut().push(new.clone());
        // Every backend gives the new pane the focus.
        *self.focused.borrow_mut() = new.clone();
        self.ops.borrow_mut().push(Op::Split {
            divided,
            new: new.clone(),
        });
        Ok(new)
    }
    fn run_command(&self, _: &PaneId, _: &str, _: &CommandOptions) -> Result<(), MuxError> {
        Ok(())
    }
    fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
        Ok(())
    }
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        self.ops.borrow_mut().push(Op::Focus(pane.clone()));
        match self.backend {
            Backend::Tmux | Backend::Zellij => *self.focused.borrow_mut() = pane.clone(),
            // `select <window>` shows the window in the focused region; the
            // focus stays in that region.
            Backend::Screen => {}
        }
        Ok(())
    }
    fn list_windows(&self, _title: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        Ok(Vec::new())
    }
    fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        Ok(self.panes.borrow().clone())
    }
    fn tag_pane(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
        self.ops.borrow_mut().push(Op::Tag(pane.clone(), format!("{key}={value}")));
        match self.backend {
            Backend::Tmux => {
                self.options.borrow_mut().insert((pane.clone(), key.into()), value.into());
            }
            Backend::Zellij | Backend::Screen => {
                let mut names = self.names.borrow_mut();
                let merged =
                    merge_pane_marker_name(names.get(pane).map(String::as_str), key, value)?;
                names.insert(pane.clone(), merged);
            }
        }
        Ok(())
    }
    fn find_tagged_panes(&self, key: &str, value: &str) -> Result<Vec<TaggedPane>, MuxError> {
        let found: Vec<PaneId> = match self.backend {
            Backend::Tmux => self
                .options
                .borrow()
                .iter()
                .filter(|((_, k), v)| k == key && *v == value)
                .map(|((pane, _), _)| pane.clone())
                .collect(),
            Backend::Zellij | Backend::Screen => self
                .names
                .borrow()
                .iter()
                .filter(|(_, name)| pane_marker_name_carries(name, key, value))
                .map(|(pane, _)| pane.clone())
                .collect(),
        };
        Ok(found
            .into_iter()
            .map(|pane| TaggedPane {
                window: "w".into(),
                pane,
            })
            .collect())
    }
    fn pane_markers_replace_window_titles(&self) -> bool {
        self.backend == Backend::Screen
    }
    fn split_pane_splits_the_focused_pane(&self) -> bool {
        self.backend == Backend::Zellij
    }
    fn can_split_a_chosen_pane(&self) -> bool {
        self.backend != Backend::Screen
    }
    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        Ok(Some(self.anchor.clone()))
    }
}
