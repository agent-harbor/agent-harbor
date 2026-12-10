// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Placing a session **attachment** in the user's terminal multiplexer
//! (Self-Hosted-Fleet M6, `specs/Self-Hosted-Fleet.md` §3.5 "Placement in the
//! user's multiplexer").
//!
//! An attachment is a pane running `ah session attach <id>`: it repaints the
//! session's PTY and forwards keystrokes to it. Placing one uses the same
//! `SplitMode` → placement algorithm the dashboard's session launcher uses
//! ([`AwMultiplexer::place_task_layout`]) — this module adds only what is
//! specific to attachments:
//!
//! - **Identity.** A pane showing session X carries the pane marker
//!   [`ATTACH_SESSION_MARKER`] `= X` ([`Multiplexer::tag_pane`]). Placing X
//!   again finds that pane ([`find_attach_placement`]) and focuses it instead
//!   of opening a duplicate. A backend without pane markers falls back to the
//!   window title: a `none` placement's window is titled after the session
//!   ([`attach_window_title`]), or after the caller's `--title`.
//! - **Nothing else.** The attach command itself (which server, read-only, …)
//!   is the caller's: this module never builds, inspects or logs it beyond
//!   its length, so a command line can never leak through here.

use std::path::Path;

use ah_domain_types::SplitMode;
use ah_mux_core::{Multiplexer, MuxError, PaneId, TaggedPane, WindowId};

use crate::{AwMultiplexer, AwMuxError, LayoutConfig, PaneRole};

/// The pane-marker key an attachment pane carries; its value is the session
/// id the pane attaches to.
pub const ATTACH_SESSION_MARKER: &str = "ah_attach_session";

/// The default title of a window opened for an attachment to `session_id`
/// ("a new full window named after the session").
pub fn attach_window_title(session_id: &str) -> String {
    format!("ah-attach-{session_id}")
}

/// What to place.
#[derive(Debug, Clone)]
pub struct AttachPlacementRequest<'a> {
    /// The session the pane attaches to (the marker value).
    pub session_id: &'a str,
    /// The shell command line the pane runs (`ah session attach …`).
    pub command: &'a str,
    /// Working directory of the new pane.
    pub cwd: &'a Path,
    /// `None` opens a window; the others split the current window.
    pub split_mode: SplitMode,
    /// Title of a newly opened window; defaults to [`attach_window_title`].
    pub title: Option<&'a str>,
    /// Bring the placement to the front.
    pub focus: bool,
}

impl AttachPlacementRequest<'_> {
    fn window_title(&self) -> String {
        self.title
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| attach_window_title(self.session_id))
    }
}

/// What [`open_or_focus_attach`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachPlacement {
    /// A pane already attached to the session was found and focused.
    Focused {
        window: WindowId,
        /// `None` when the placement was found by window title only.
        pane: Option<PaneId>,
    },
    /// A new window or pane was opened.
    Opened {
        window: WindowId,
        pane: PaneId,
        /// The mode actually used: `None` when a requested split fell back
        /// to a new window.
        split_mode: SplitMode,
        /// Why a requested split was not possible, when it fell back.
        split_fallback: Option<String>,
        /// Whether the pane carries the session marker. `false` on backends
        /// without pane markers, and for a window placement on a backend
        /// whose markers are window titles: there the window's title
        /// identifies it.
        tagged: bool,
    },
}

impl AttachPlacement {
    /// Whether placing the same session again will find this placement and
    /// focus it rather than open another: a marked pane, or a window, which
    /// its title identifies. `false` for an unmarked split pane (a backend
    /// with no way to mark panes) — callers say so to the user.
    pub fn will_be_found_again(&self) -> bool {
        match self {
            Self::Focused { .. } => true,
            Self::Opened {
                tagged, split_mode, ..
            } => *tagged || *split_mode == SplitMode::None,
        }
    }
}

/// The placement already attached to `session_id`, if any.
///
/// See [`find_marked_placement`]; the title searched when the backend has no
/// separate pane markers is `title`, or the session's default window title
/// when `None`.
pub fn find_attach_placement(
    mux: &(impl Multiplexer + ?Sized),
    session_id: &str,
    title: Option<&str>,
) -> Result<Option<TaggedPane>, AwMuxError> {
    let title = title.map(ToOwned::to_owned).unwrap_or_else(|| attach_window_title(session_id));
    Ok(find_marked_placement(
        mux,
        ATTACH_SESSION_MARKER,
        session_id,
        &title,
    )?)
}

/// The first live pane marked `key = value`, if any: the find half of every
/// find-then-focus placement (attachments here, workspace tools in
/// [`crate::workspace_tool_placement`]).
///
/// Pane markers are authoritative where the backend keeps them apart from
/// window titles (tmux pane options, zellij pane names). Otherwise — no
/// markers at all, or markers that are window titles (GNU screen), where a
/// window placement keeps its own title instead of a marker — the first
/// window whose title is exactly `title` is reported
/// ([`Multiplexer::list_windows_titled`]; a substring match would take the
/// window of session `s-10` for that of `s-1`), as a [`TaggedPane`] whose
/// pane is the window itself. A failure to list windows in the fallback, or
/// is treated as "none found"; a backend that cannot match a title exactly
/// falls back to its substring lookup ([`Multiplexer::list_windows`]), as
/// before exact matching existed. The worst case is a second window, never a
/// refusal to open the first; only the substring fallback can still take
/// another session's window (`s-10`'s for `s-1`).
pub fn find_marked_placement(
    mux: &(impl Multiplexer + ?Sized),
    key: &str,
    value: &str,
    title: &str,
) -> Result<Option<TaggedPane>, MuxError> {
    match mux.find_tagged_panes(key, value) {
        Ok(panes) if !panes.is_empty() => Ok(panes.into_iter().next()),
        Ok(_) if !mux.pane_markers_replace_window_titles() => Ok(None),
        Ok(_) | Err(MuxError::NotAvailable(_)) => match mux.list_windows_titled(title) {
            Ok(windows) => Ok(windows.into_iter().next().map(|window| TaggedPane {
                pane: window.clone(),
                window,
            })),
            // Backends without an exact-title lookup (iTerm2, Ghostty, Tilix,
            // Windows Terminal, the editor backends) keep the substring
            // lookup they had before exact matching existed, so a second
            // press still focuses there; the `s-1`/`s-10` collision remains
            // on those backends only (M3 Follow-up Tasks).
            Err(MuxError::NotAvailable(_)) => match mux.list_windows(Some(title)) {
                Ok(windows) => Ok(windows.into_iter().next().map(|window| TaggedPane {
                    pane: window.clone(),
                    window,
                })),
                Err(err) => {
                    tracing::warn!(
                        multiplexer = mux.id(),
                        error = %err,
                        marker = key,
                        "could not list windows to find an existing placement; opening a new one"
                    );
                    Ok(None)
                }
            },
            Err(err) => {
                tracing::warn!(
                    multiplexer = mux.id(),
                    error = %err,
                    marker = key,
                    "could not list windows to find an existing placement; opening a new one"
                );
                Ok(None)
            }
        },
        Err(err) => Err(err),
    }
}

/// Focus the placement already attached to the request's session, or open
/// one with the dashboard's placement algorithm and mark it.
///
/// The session id must be shaped like one
/// ([`ah_domain_types::session_id::validate_session_id`]): it names the
/// window (`ah-attach-<id>`) and marks the pane, and `ah session attach
/// --running` passes ids exactly as a server lists them, so an id holding a
/// multiplexer's syntax — a tmux `#(cmd)` (#354) — is refused with
/// [`AwMuxError::InvalidSessionId`] before the multiplexer is asked anything.
pub fn open_or_focus_attach<M: Multiplexer>(
    mux: &AwMultiplexer<M>,
    request: &AttachPlacementRequest<'_>,
) -> Result<AttachPlacement, AwMuxError> {
    ah_domain_types::session_id::validate_session_id(request.session_id)?;
    let inner = mux.inner();
    let title = request.window_title();
    if let Some(existing) = find_attach_placement(inner, request.session_id, Some(&title))? {
        focus_existing(inner, &existing);
        // A title-only match reports the window as its own "pane"; do not
        // pretend it is a pane id.
        let pane = (existing.pane != existing.window).then_some(existing.pane);
        return Ok(AttachPlacement::Focused {
            window: existing.window,
            pane,
        });
    }

    let config = LayoutConfig {
        task_id: request.session_id,
        working_dir: request.cwd,
        editor_cmd: None,
        agent_cmd: request.command,
        log_cmd: None,
        split_mode: request.split_mode,
        focus: request.focus,
        env: None,
        title: Some(&title),
    };
    let placed = mux.place_task_layout(&config)?;
    let window = placed.layout.window_id.clone();
    let pane = placed
        .layout
        .panes
        .get(&PaneRole::Agent)
        .cloned()
        .unwrap_or_else(|| window.clone());

    // A window placement on a backend whose markers are window titles keeps
    // the title it was opened with: that title is what finds it again.
    let opened_window = placed.split_fallback.is_some() || request.split_mode == SplitMode::None;
    let keep_title = opened_window && inner.pane_markers_replace_window_titles();
    let tagged = match keep_title {
        true => false,
        false => match inner.tag_pane(&pane, ATTACH_SESSION_MARKER, request.session_id) {
            Ok(()) => true,
            Err(MuxError::NotAvailable(_)) => false,
            Err(err) => {
                // The attachment runs regardless; only re-finding it is lost,
                // and the window title still identifies a `none` placement.
                tracing::warn!(
                    multiplexer = inner.id(),
                    pane = %pane,
                    error = %err,
                    "could not mark the attachment pane; it will not be found again by marker"
                );
                false
            }
        },
    };

    Ok(AttachPlacement::Opened {
        window,
        pane,
        split_mode: if placed.split_fallback.is_some() {
            SplitMode::None
        } else {
            request.split_mode
        },
        split_fallback: placed.split_fallback,
        tagged,
    })
}

/// Bring an existing placement to the front, best effort: a placement that
/// is already open and cannot be focused is still not duplicated.
pub(crate) fn focus_existing(mux: &(impl Multiplexer + ?Sized), existing: &TaggedPane) {
    if let Err(err) = mux.focus_window(&existing.window) {
        tracing::debug!(multiplexer = mux.id(), error = %err, "focus_window failed");
    }
    if existing.pane != existing.window {
        if let Err(err) = mux.focus_pane(&existing.pane) {
            tracing::debug!(multiplexer = mux.id(), error = %err, "focus_pane failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_mux_core::{CommandOptions, SplitDirection, WindowOptions};
    use std::cell::RefCell;

    /// An in-memory multiplexer recording what was asked of it.
    #[derive(Default)]
    struct FakeMux {
        markers: bool,
        /// Markers are window titles (GNU screen).
        title_markers: bool,
        in_pane: bool,
        windows: RefCell<Vec<(String, String)>>, // (window id, title)
        splits: RefCell<Vec<(SplitDirection, String)>>,
        tags: RefCell<Vec<(String, String, String)>>, // (pane, key, value)
        focused: RefCell<Vec<String>>,
    }

    impl Multiplexer for FakeMux {
        fn id(&self) -> &'static str {
            "fake"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            None
        }
        fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
            let mut windows = self.windows.borrow_mut();
            let id = format!("w{}", windows.len());
            windows.push((id.clone(), opts.title.unwrap_or_default().to_string()));
            Ok(id)
        }
        fn split_pane(
            &self,
            _window: Option<&WindowId>,
            _target: Option<&PaneId>,
            dir: SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            let mut splits = self.splits.borrow_mut();
            splits.push((dir, initial_cmd.unwrap_or_default().to_string()));
            Ok(format!("p{}", splits.len()))
        }
        fn run_command(&self, _: &PaneId, _: &str, _: &CommandOptions) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
            self.focused.borrow_mut().push(window.clone());
            Ok(())
        }
        fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
            self.focused.borrow_mut().push(pane.clone());
            Ok(())
        }
        fn list_windows(&self, title: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(self
                .windows
                .borrow()
                .iter()
                .filter(|(_, t)| title.is_none_or(|title| t.contains(title)))
                .map(|(id, _)| id.clone())
                .collect())
        }
        fn list_windows_titled(&self, title: &str) -> Result<Vec<WindowId>, MuxError> {
            Ok(self
                .windows
                .borrow()
                .iter()
                .filter(|(_, t)| t == title)
                .map(|(id, _)| id.clone())
                .collect())
        }
        fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(vec![format!("{window}.0")])
        }
        fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
            Ok(self.in_pane.then(|| "w-current.0".to_string()))
        }
        fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
            Ok(self.in_pane.then(|| "w-current".to_string()))
        }
        fn tag_pane(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
            if !self.markers {
                return Err(MuxError::NotAvailable("fake"));
            }
            self.tags.borrow_mut().push((pane.clone(), key.into(), value.into()));
            Ok(())
        }
        fn pane_markers_replace_window_titles(&self) -> bool {
            self.title_markers
        }
        fn find_tagged_panes(&self, key: &str, value: &str) -> Result<Vec<TaggedPane>, MuxError> {
            if !self.markers {
                return Err(MuxError::NotAvailable("fake"));
            }
            Ok(self
                .tags
                .borrow()
                .iter()
                .filter(|(_, k, v)| k == key && v == value)
                .map(|(pane, _, _)| TaggedPane {
                    window: pane.split('.').next().unwrap_or_default().to_string(),
                    pane: pane.clone(),
                })
                .collect())
        }
    }

    fn request(session_id: &str, split_mode: SplitMode) -> AttachPlacementRequest<'_> {
        AttachPlacementRequest {
            session_id,
            command: "ah session attach s-1",
            cwd: Path::new("/"),
            split_mode,
            title: None,
            focus: true,
        }
    }

    /// `none` opens a window named after the session and marks its pane; the
    /// second placement of the same session focuses that pane instead of
    /// opening another window.
    #[test]
    fn none_opens_a_marked_window_once() {
        let mux = AwMultiplexer::new(FakeMux {
            markers: true,
            ..FakeMux::default()
        });
        let first = open_or_focus_attach(&mux, &request("s-1", SplitMode::None)).expect("open");
        assert_eq!(
            first,
            AttachPlacement::Opened {
                window: "w0".into(),
                pane: "w0.0".into(),
                split_mode: SplitMode::None,
                split_fallback: None,
                tagged: true,
            }
        );
        assert_eq!(mux.inner().windows.borrow()[0].1, "ah-attach-s-1");

        let second = open_or_focus_attach(&mux, &request("s-1", SplitMode::None)).expect("focus");
        assert_eq!(
            second,
            AttachPlacement::Focused {
                window: "w0".into(),
                pane: Some("w0.0".into()),
            }
        );
        assert_eq!(mux.inner().windows.borrow().len(), 1, "no duplicate window");
        assert!(mux.inner().focused.borrow().contains(&"w0.0".to_string()));

        // Another session is not mistaken for this one.
        let other = open_or_focus_attach(&mux, &request("s-2", SplitMode::None)).expect("open");
        assert!(matches!(other, AttachPlacement::Opened { .. }), "{other:?}");
    }

    /// Split modes split the current pane in the dashboard's direction for
    /// that mode and mark the new pane.
    #[test]
    fn split_modes_split_in_the_shared_direction() {
        let mux = AwMultiplexer::new(FakeMux {
            markers: true,
            in_pane: true,
            ..FakeMux::default()
        });
        for (index, mode) in [SplitMode::Horizontal, SplitMode::Vertical, SplitMode::Auto]
            .into_iter()
            .enumerate()
        {
            let session = format!("s-{index}");
            let placed = open_or_focus_attach(&mux, &request(&session, mode)).expect("split");
            let AttachPlacement::Opened {
                split_mode, tagged, ..
            } = placed
            else {
                panic!("expected a new pane, got {placed:?}");
            };
            assert_eq!(split_mode, mode);
            assert!(tagged);
            assert_eq!(
                mux.inner().splits.borrow()[index].0,
                crate::split_direction_for_split_mode(mode)
            );
        }
        assert!(mux.inner().windows.borrow().is_empty(), "no window opened");
    }

    /// A split asked for outside any pane of this multiplexer opens a window
    /// instead (the dashboard's rule) and says why.
    #[test]
    fn a_split_outside_a_pane_falls_back_to_a_window() {
        let mux = AwMultiplexer::new(FakeMux {
            markers: true,
            ..FakeMux::default()
        });
        let placed =
            open_or_focus_attach(&mux, &request("s-1", SplitMode::Vertical)).expect("fallback");
        let AttachPlacement::Opened {
            split_mode,
            split_fallback,
            ..
        } = placed
        else {
            panic!("expected a new window, got {placed:?}");
        };
        assert_eq!(split_mode, SplitMode::None);
        assert!(
            split_fallback.as_deref().is_some_and(|why| why.contains("multiplexer pane")),
            "{split_fallback:?}"
        );
        assert_eq!(mux.inner().windows.borrow().len(), 1);
    }

    /// A backend whose markers are window titles (GNU screen): a window
    /// placement keeps the title it was opened with (it is not marked, which
    /// would replace that title) and is found again by it; a split pane is
    /// marked and found again by its marker.
    #[test]
    fn title_marker_backends_keep_window_titles_and_mark_splits() {
        let mux = AwMultiplexer::new(FakeMux {
            markers: true,
            title_markers: true,
            in_pane: true,
            ..FakeMux::default()
        });
        let window = open_or_focus_attach(&mux, &request("s-1", SplitMode::None)).expect("open");
        assert!(
            matches!(window, AttachPlacement::Opened { tagged: false, .. }),
            "{window:?}"
        );
        assert!(window.will_be_found_again());
        assert!(
            mux.inner().tags.borrow().is_empty(),
            "the window keeps its title"
        );
        assert_eq!(
            open_or_focus_attach(&mux, &request("s-1", SplitMode::None)).expect("focus"),
            AttachPlacement::Focused {
                window: "w0".into(),
                pane: None,
            }
        );

        let split =
            open_or_focus_attach(&mux, &request("s-2", SplitMode::Vertical)).expect("split");
        assert!(
            matches!(split, AttachPlacement::Opened { tagged: true, .. }),
            "{split:?}"
        );
        assert_eq!(
            open_or_focus_attach(&mux, &request("s-2", SplitMode::Vertical)).expect("focus"),
            // A screen window is its own pane: reported as the window.
            AttachPlacement::Focused {
                window: "p1".into(),
                pane: None,
            }
        );
        assert_eq!(mux.inner().splits.borrow().len(), 1, "no second split");
    }

    /// A split pane on a backend that cannot mark panes is placed, but will
    /// not be found again — which the caller is told.
    #[test]
    fn an_unmarked_split_is_reported_as_not_found_again() {
        let mux = AwMultiplexer::new(FakeMux {
            in_pane: true,
            ..FakeMux::default()
        });
        let split = open_or_focus_attach(&mux, &request("s-1", SplitMode::Auto)).expect("split");
        assert!(
            matches!(split, AttachPlacement::Opened { tagged: false, .. }),
            "{split:?}"
        );
        assert!(!split.will_be_found_again());
    }

    /// Without pane markers a window placement is found again by its title —
    /// the default one or the caller's `--title`.
    #[test]
    fn without_markers_the_window_title_identifies_the_placement() {
        let mux = AwMultiplexer::new(FakeMux::default());
        let opened = open_or_focus_attach(&mux, &request("s-1", SplitMode::None)).expect("open");
        assert!(
            matches!(opened, AttachPlacement::Opened { tagged: false, .. }),
            "{opened:?}"
        );
        let again = open_or_focus_attach(&mux, &request("s-1", SplitMode::None)).expect("focus");
        assert_eq!(
            again,
            AttachPlacement::Focused {
                window: "w0".into(),
                pane: None,
            }
        );

        let titled = AttachPlacementRequest {
            title: Some("my agent"),
            ..request("s-9", SplitMode::None)
        };
        assert!(matches!(
            open_or_focus_attach(&mux, &titled).expect("open"),
            AttachPlacement::Opened { .. }
        ));
        assert!(matches!(
            open_or_focus_attach(&mux, &titled).expect("focus"),
            AttachPlacement::Focused { .. }
        ));
        assert_eq!(mux.inner().windows.borrow().len(), 2);
    }
}

/// The placement on a real tmux server (#354): the session id names the
/// window (`ah-attach-<id>`), and tmux expands formats in a window name, where
/// `#(cmd)` runs a shell command ([`crate::test_tmux`]).
#[cfg(all(test, unix))]
mod real_tmux_tests {
    use super::*;
    use crate::test_tmux::PrivateTmux;

    fn request<'a>(
        session_id: &'a str,
        title: Option<&'a str>,
        cwd: &'a Path,
    ) -> AttachPlacementRequest<'a> {
        AttachPlacementRequest {
            session_id,
            command: "sleep 60",
            cwd,
            split_mode: SplitMode::None,
            title,
            focus: false,
        }
    }

    /// `ah session attach --running` places every id a server lists, so an id
    /// is a server's word. One holding a tmux format is refused before tmux
    /// is asked anything: no command runs and no window opens.
    #[test]
    fn attach_refuses_a_session_id_holding_a_tmux_format() {
        let Some(tmux) = PrivateTmux::start() else {
            return;
        };
        let mux = AwMultiplexer::new(tmux.multiplexer());
        let before = tmux.window_names();
        let session_id = r#"s1#(touch "$AH_TEST_MARKER")"#;
        let result = open_or_focus_attach(&mux, &request(session_id, None, tmux.scratch()));
        let ran = tmux.job_ran();
        let after = tmux.window_names();
        assert!(
            !ran,
            "the session id's `#(...)` ran a shell command (socket {})",
            tmux.socket()
        );
        assert!(
            result.is_err(),
            "the session id must be refused: {result:?}"
        );
        assert_eq!(after, before, "no window may open for a refused id");
    }

    /// A caller's `--title` is the user's own and may hold a `#`: it reaches
    /// tmux literally, so nothing runs and the window carries it exactly; the
    /// pane is marked with the session id and found again by it.
    #[test]
    fn attach_title_holding_a_tmux_format_runs_nothing() {
        let Some(tmux) = PrivateTmux::start() else {
            return;
        };
        let mux = AwMultiplexer::new(tmux.multiplexer());
        let title = r#"mine #(touch "$AH_TEST_MARKER") #{session_name} ##"#;
        let placed = open_or_focus_attach(&mux, &request("s-title-1", Some(title), tmux.scratch()))
            .expect("place the attachment");
        let ran = tmux.job_ran();
        let names = tmux.window_names();
        assert!(
            !ran,
            "the title's `#(...)` ran a shell command (socket {})",
            tmux.socket()
        );
        assert!(
            names.iter().any(|name| name == title),
            "the window must be titled exactly {title:?}; tmux has {names:?}"
        );
        assert!(
            matches!(placed, AttachPlacement::Opened { tagged: true, .. }),
            "{placed:?}"
        );
        let again = open_or_focus_attach(&mux, &request("s-title-1", Some(title), tmux.scratch()))
            .expect("place it again");
        assert!(
            matches!(again, AttachPlacement::Focused { .. }),
            "{again:?}"
        );
    }

    /// The control: ordinary session ids — a UUID, a review child's
    /// `<run>.<reviewer>`, a multi-agent `<uuid>-<n>` — each open one window
    /// named after the session, and placing one again focuses it.
    #[test]
    fn attach_places_ordinary_session_ids_once() {
        let Some(tmux) = PrivateTmux::start() else {
            return;
        };
        let mux = AwMultiplexer::new(tmux.multiplexer());
        for id in [
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f",
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f.security-injection",
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f-2",
        ] {
            let placed = open_or_focus_attach(&mux, &request(id, None, tmux.scratch()))
                .unwrap_or_else(|err| panic!("place {id}: {err}"));
            assert!(
                matches!(placed, AttachPlacement::Opened { tagged: true, .. }),
                "{placed:?}"
            );
            let names = tmux.window_names();
            assert!(
                names.contains(&attach_window_title(id)),
                "a window named after {id} must exist; tmux has {names:?}"
            );
            let again = open_or_focus_attach(&mux, &request(id, None, tmux.scratch()))
                .unwrap_or_else(|err| panic!("place {id} again: {err}"));
            assert!(
                matches!(again, AttachPlacement::Focused { .. }),
                "{again:?}"
            );
        }
        assert!(!tmux.job_ran());
    }
}
