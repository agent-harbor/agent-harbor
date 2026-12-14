// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform dispatch for desktop automation primitives.
//!
//! Every `ah desktop` verb needs the same handful of operations — read the
//! accessibility tree, act on an element, synthesize input — but the machinery
//! behind them is per-platform:
//!
//! | Platform | Tree source | Element actions | Raw input |
//! |----------|-------------|-----------------|-----------|
//! | Linux    | AT-SPI via the Appium WebDriver session | Appium | Appium actions / virtual pointer |
//! | macOS, current-user | Appium **Mac2** WebDriver session | Mac2 | `CGEvent` |
//! | macOS, isolated executor session | `AXUIElement`, inside the managed image's Aqua session | `AXUIElement` | `CGEvent` |
//!
//! The macOS isolated row is Computer-Use **M3.c**; [`super::macos_isolated`]
//! explains why it cannot use Mac2 (XCTest needs a full Xcode the managed image
//! does not carry) and why the work is dispatched through
//! `launchctl bootstrap gui/<uid>` rather than simply run (TCC attributes to the
//! responsible process, and the image revokes the blanket `sshd` grant).
//!
//! Routing through one module keeps the per-verb command code platform-free,
//! so a change to the vocabulary or the session-resolution rules lands in a
//! single place instead of fifteen `#[cfg]` blocks.
//!
//! Mock sessions short-circuit ahead of both, so tests exercise the command
//! surface without a desktop of any kind.
//!
//! When the GuiAssert desktop substrate is selected (`--substrate guiassert`,
//! `AH_DESKTOP_SUBSTRATE`; see [`super::substrate`] and
//! `specs/Computer-Use/GuiAssert-Substrate.md`), [`fetch_tree`] and
//! [`perform_action`] go through the GuiAssert binding ahead of everything
//! else, the mock session included: an explicit selection reaches GuiAssert or
//! fails, and is never answered by another backend.
//!
//! # Why macOS reads go through Mac2 rather than `AXUIElement`
//!
//! Computer-Use M3.a pins Appium Mac2 (deliverable 1) and then asks for the
//! read/write tools to be built on it. Both halves matter:
//!
//! * The tree comes back over the same WebDriver contract Linux uses, so
//!   the `macos_appium` reader can emit the identical [`AccessibilityNode`] JSON
//!   with no macOS-specific shape (deliverable 3).
//! * The automation's liveness becomes an observable, recoverable property of
//!   a server process instead of an in-process API that answers an empty tree
//!   when something is wrong. That is what makes
//!   `ah desktop session restart-appium` meaningful at all.
//!
//! [`super::macos_substrate`] keeps the jobs that have no WebDriver
//! equivalent — `CGEvent` keyboard and pointer synthesis (the production input
//! path, shared with Linux's own raw-input adapters), window enumeration for
//! the GUI launchers, and the Accessibility-permission probe used by
//! `ah desktop doctor`.

use ah_domain_types::desktop_protocol::AccessibilityNode;
use anyhow::Result;

/// Resolve the accessibility tree for `app` (or the whole desktop).
pub async fn fetch_tree(
    session: Option<&str>,
    force_new: bool,
    endpoint: &str,
    app: Option<&str>,
    max_depth: u32,
) -> Result<AccessibilityNode> {
    // GuiAssert desktop substrate (GA3). Checked before the mock session: an
    // explicit `--substrate guiassert` must reach GuiAssert (or fail), never
    // quietly answer from another fixture.
    if let Some(ga) = super::substrate::binding()? {
        return super::substrate::fetch_tree(&ga, session, app, max_depth).await;
    }

    // A mock session must win on every platform: it is how the command surface
    // is tested where no desktop exists at all.
    if let Some(tree) = super::session::mock_tree_if_mock_session(session, endpoint).await? {
        return Ok(tree);
    }

    #[cfg(target_os = "macos")]
    {
        // Computer-Use M3.c: the managed executor image's long-lived
        // `agent-harbor` Aqua session reads through `AXUIElement`, not Mac2 —
        // Mac2 is XCTest and needs a full Xcode the image does not carry. See
        // `super::macos_isolated`.
        if let Some(isolated) = super::macos_isolated::active()? {
            return isolated.fetch_tree(app, max_depth).await;
        }

        let mac2 = macos::open(session, force_new, endpoint, app).await?;
        let tree = mac2.client().read_tree(mac2.id(), max_depth).await;
        mac2.close().await;
        return tree;
    }

    #[cfg(target_os = "linux")]
    {
        let _ = max_depth;
        return super::elements::fetch_tree_for_provider(session, force_new, endpoint, app).await;
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (session, force_new, endpoint, app, max_depth);
        anyhow::bail!(
            "desktop automation is implemented for Linux and macOS; \
             this platform has no accessibility provider"
        )
    }
}

/// Type text at the current keyboard focus.
///
/// Stays on `CGEvent` rather than WebDriver `sendKeys`: this is the production
/// keyboard path, the one that delivers a real HID-level event to whatever owns
/// focus, so an application's key-equivalent handling (menu shortcuts, field
/// editors) sees exactly what a human would produce.
pub async fn type_text(text: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if let Some(isolated) = super::macos_isolated::active()? {
            return isolated.type_text(text).await;
        }
        let text = text.to_string();
        return tokio::task::spawn_blocking(move || super::macos_substrate::type_text(&text))
            .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = text;
        anyhow::bail!("typing is routed through the Appium session on this platform")
    }
}

/// Press a key combination such as `cmd+shift+p` or `Return`.
pub async fn press_key(combo: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if let Some(isolated) = super::macos_isolated::active()? {
            return isolated.press_key(combo).await;
        }
        let combo = combo.to_string();
        return tokio::task::spawn_blocking(move || super::macos_substrate::press_key(&combo))
            .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = combo;
        anyhow::bail!("key events are routed through the Appium session on this platform")
    }
}

/// Perform an accessibility action on the element at `path`.
pub async fn perform_action(
    session: Option<&str>,
    force_new: bool,
    endpoint: &str,
    app: Option<&str>,
    path: &str,
    action: &str,
    value: Option<&str>,
) -> Result<()> {
    if let Some(ga) = super::substrate::binding()? {
        let _ = (force_new, endpoint, app);
        return super::substrate::perform_action(&ga, session, path, action, value)
            .await
            .map(|_| ());
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(isolated) = super::macos_isolated::active()? {
            return isolated.perform_action(path, action, value).await;
        }
        let mac2 = macos::open(session, force_new, endpoint, app).await?;
        let outcome = async {
            let element = mac2.client().element_at_path(mac2.id(), path).await?;
            mac2.client().perform_action(mac2.id(), &element, action, value).await
        }
        .await;
        mac2.close().await;
        return outcome;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (session, force_new, endpoint, app, path, action, value);
        anyhow::bail!("element actions are routed through the Appium session on this platform")
    }
}

/// Give keyboard focus to the element at `path`.
pub async fn focus_element(
    session: Option<&str>,
    force_new: bool,
    endpoint: &str,
    app: Option<&str>,
    path: &str,
) -> Result<()> {
    perform_action(session, force_new, endpoint, app, path, "focus", None).await
}

/// Click at absolute screen coordinates.
pub async fn click_at(x: f64, y: f64, button: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if let Some(isolated) = super::macos_isolated::active()? {
            return isolated.click_at(x, y, button).await;
        }
        let button = button.to_string();
        return tokio::task::spawn_blocking(move || {
            super::macos_substrate::click_at(x, y, &button)
        })
        .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (x, y, button);
        anyhow::bail!("pointer events are routed through the Appium session on this platform")
    }
}

/// Scroll at absolute screen coordinates by a number of lines.
pub async fn scroll_at(x: f64, y: f64, delta_y: i32) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        return tokio::task::spawn_blocking(move || {
            super::macos_substrate::scroll_at(x, y, delta_y)
        })
        .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (x, y, delta_y);
        anyhow::bail!("scroll events are routed through the Appium session on this platform")
    }
}

/// Drag from one screen coordinate to another.
pub async fn drag(from: (f64, f64), to: (f64, f64)) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        return tokio::task::spawn_blocking(move || super::macos_substrate::drag(from, to)).await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (from, to);
        anyhow::bail!("drag events are routed through the Appium session on this platform")
    }
}

// ---------------------------------------------------------------------------
// The two macOS listings
// ---------------------------------------------------------------------------
//
// These two have no cross-platform signature, and inventing one would be a
// lie rather than an abstraction: `ah desktop windows` has no Linux
// implementation at all, and the two `list-apps` implementations describe
// different things (AT-SPI `role`/`states`/`childCount` read out of an
// accessibility tree, versus a Launch Services `{name, pid}`). M3.c therefore
// named the macOS shapes locally — [`super::macos_substrate::WindowInfo`] and
// [`super::macos_substrate::MacAppSummary`] — rather than promoting either
// into `ah-domain-types`, and that decision is asserted by the M3.c listings
// suite.
//
// What they *do* share with the rest of this module is the routing rule, and
// that is why they live here rather than in the two command files: the CLI
// verbs ([`super::windows::WindowsArgs`], [`super::convenience::ListAppsArgs`])
// and the MCP server ([`super::mcp_exec`]) must be the *same code path*, not
// two implementations kept in step by hand. That is the invariant
// `e2e_macos_isolated_session_cli_and_mcp_contract_match` measures for the
// tree, and the listings suite now measures for these two.

/// List the applications with a GUI presence, as the CLI's `ah desktop
/// list-apps` and the MCP server's `desktop_list_apps` both see them.
///
/// Computer-Use M3.c: `lsappinfo` answers for the *caller's* Launch Services
/// session, so on the managed image an SSH child enumerates its own (empty)
/// session rather than the isolated one — a silently impoverished answer rather
/// than a refusal, which is precisely why this verb has to be dispatched too.
#[cfg(target_os = "macos")]
pub async fn list_apps() -> Result<Vec<super::macos_substrate::MacAppSummary>> {
    // `!running_inside()`: the dispatched job *is* the ordinary code path, so
    // routing it back through here would dispatch a job from inside a job.
    if let Some(isolated) = super::macos_isolated::active()? {
        if !isolated.running_inside() {
            return isolated.list_apps().await;
        }
    }

    Ok(super::macos_substrate::list_running_apps()?.iter().map(Into::into).collect())
}

/// List top-level windows, as the CLI's `ah desktop windows` and the MCP
/// server's `desktop_windows` both see them.
///
/// Computer-Use M3.c: window enumeration goes through `AXUIElement`, which TCC
/// gates on the *responsible process*; over SSH on the managed image that is
/// `sshd`, whose blanket grants the image deliberately revokes.
///
/// When the read is dispatched, the filters travel *with* the dispatch and what
/// comes back is already filtered — see [`super::macos_isolated::windows_argv`]
/// for why the inner leg is kept the single authority on what a filter means.
/// The local branch below is therefore the only place the same three filters are
/// spelled out a second time, and it is the branch the dispatched job itself
/// runs.
#[cfg(target_os = "macos")]
pub async fn list_windows(
    app: Option<&str>,
    focused: bool,
    workspace: Option<&str>,
) -> Result<Vec<super::macos_substrate::WindowInfo>> {
    if let Some(isolated) = super::macos_isolated::active()? {
        if !isolated.running_inside() {
            return isolated.list_windows(app, focused, workspace).await;
        }
    }

    let owned_app = app.map(str::to_string);
    let mut windows = tokio::task::spawn_blocking(move || {
        super::macos_substrate::list_windows(owned_app.as_deref())
    })
    .await??;

    if focused {
        windows.retain(|window| window.focused);
    }

    if let Some(workspace) = workspace {
        windows.retain(|window| {
            window.document.as_deref().is_some_and(|doc| doc.contains(workspace))
                || window.title.contains(workspace)
        });
    }

    Ok(windows)
}

/// Whether this platform drives the user's real, already-running desktop.
///
/// Callers surface this so an operator understands that automation is about to
/// move their cursor and type into their session, rather than into an isolated
/// nested one.
pub fn drives_local_session() -> bool {
    // Computer-Use M3.c: on the managed executor image the automation goes into
    // the `agent-harbor` account's own Aqua session, not the operator's, so the
    // warning this gates would be false there.
    #[cfg(target_os = "macos")]
    if super::macos_isolated::selected() {
        return false;
    }
    cfg!(target_os = "macos")
}

// ---------------------------------------------------------------------------
// macOS: one Mac2 WebDriver session per command
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod macos {
    use anyhow::{Context, Result};

    use super::super::macos_appium::Mac2Client;

    /// A WebDriver session held open for the duration of one CLI command.
    ///
    /// Scoped per command rather than per desktop session, for the same reason
    /// the Linux provider does it: Mac2 expires an idle session on its own
    /// `newCommandTimeout`, so a cached id would be a liveness bug waiting to
    /// happen. The expensive part — building and launching WebDriverAgentMac —
    /// is paid once by the *server*, not once per WebDriver session, so a fresh
    /// session costs a few hundred milliseconds.
    pub(super) struct Mac2Session {
        client: Mac2Client,
        webdriver_session_id: String,
    }

    /// Resolve the desktop session, verify its Appium server is alive, and open
    /// a Mac2 WebDriver session against `app`.
    pub(super) async fn open(
        session: Option<&str>,
        force_new: bool,
        endpoint: &str,
        app: Option<&str>,
    ) -> Result<Mac2Session> {
        let target =
            super::super::session::resolve_or_create_target_session(session, force_new, endpoint)
                .await?;

        // The server's WebDriverAgent port (SEC-764), asked for explicitly too.
        let wda_port = super::super::macos_appium::load_record(&target.entity.id)
            .and_then(|record| record.wda_port);
        let client = Mac2Client::new(target.endpoint()).with_wda_port(wda_port);
        // Deliberately does *not* start a server that is not running. A read
        // has to fail when the Appium server has died, otherwise
        // `ah desktop session restart-appium` would be unobservable — every
        // command would quietly paper over the crash and the recovery contract
        // would be untestable.
        client.check_status().await.with_context(|| {
            format!(
                "no Appium server is answering at {} for desktop session {}. \
                 Start or recover it with `ah desktop session restart-appium --session {}`.",
                target.endpoint(),
                target.entity.id,
                target.entity.id,
            )
        })?;

        let bundle_id = match app {
            Some(app) => Some(super::super::macos_substrate::bundle_id_for_app(app)?),
            None => None,
        };
        let webdriver_session_id = client.create_session(bundle_id.as_deref()).await?;

        Ok(Mac2Session {
            client,
            webdriver_session_id,
        })
    }

    impl Mac2Session {
        pub(super) fn client(&self) -> &Mac2Client {
            &self.client
        }

        pub(super) fn id(&self) -> &str {
            &self.webdriver_session_id
        }

        /// Tear the WebDriver session down.
        ///
        /// Callers run their work first and close unconditionally, so a failed
        /// command does not leak a session that Mac2 would then have to expire
        /// on its own `newCommandTimeout`.
        pub(super) async fn close(self) {
            self.client.delete_session(&self.webdriver_session_id).await;
        }
    }
}
