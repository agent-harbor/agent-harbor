// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Execution of MCP `tools/call` requests (Computer-Use **M3.c**, deliverable 3).
//!
//! # Why this module exists, and what it deliberately does not do
//!
//! The MCP server historically answered every `tools/call` by echoing the
//! [`DesktopRequest`] it had parsed — a useful contract check, but not
//! automation. M3.c asks for macOS isolated-session automation to be reachable
//! *through the MCP server*, which means the server has to actually run the
//! verb.
//!
//! It runs it **through the same [`super::provider`] functions the CLI verbs
//! call**. That is the whole point: `e2e_macos_isolated_session_cli_and_mcp_contract_match`
//! asserts the two public entry points produce identical normalized payloads,
//! and the only honest way to make that true is for them to be the same code
//! path rather than two implementations kept in sync by hand.
//!
//! Execution is gated on an isolated executor session being *selected and
//! present* ([`super::macos_isolated::active`]) — with one deliberate
//! exception, the three session-scoped remote-view verbs, which manage
//! host-side processes on every platform and are therefore run ahead of that
//! gate. See [`execute_remote_view`]. Everywhere else the server
//! keeps the describe-only behaviour, because the current-user macOS and Linux
//! paths still need the Appium executor integration that is tracked separately.
//! [`execute_tool`] therefore returns:
//!
//! * `Ok(Some(value))` — the verb ran, and `value` is its production payload;
//! * `Ok(None)` — no isolated route is active, so the caller should fall back to
//!   describing the request;
//! * `Err(_)` — the route *was* active and the verb failed. This never silently
//!   degrades into a description: a failed automation call must be visible as a
//!   JSON-RPC error, not as a plausible-looking echo.

use ah_domain_types::desktop_requests::DesktopRequest;
use ah_domain_types::remote_view::{RemoteViewConfig, RemoteViewProvider};
use anyhow::Result;

use super::mcp_tools::{DesktopToolRequest, WindowsToolRequest};

/// Default tree depth for the MCP read tools, matching `ah desktop tree`'s
/// `--max-depth` default so the two entry points cannot disagree about shape.
const DEFAULT_MAX_DEPTH: u32 = 10;

/// Run `request` if a routed session is available. See the module docs for the
/// meaning of each arm.
pub async fn execute_tool(
    request: &DesktopToolRequest,
    session: Option<&str>,
    endpoint: &str,
) -> Result<Option<serde_json::Value>> {
    // The remote-view verbs run *ahead of* the `routed()` gate, and deliberately
    // so — see [`execute_remote_view`].
    if let DesktopToolRequest::Shared(shared) = request {
        if let Some(value) = execute_remote_view(shared)? {
            return Ok(Some(value));
        }
    }
    // GuiAssert desktop substrate (GA3): when it is selected every tool call
    // runs through the binding (over `guiassert serve` by default) or is
    // refused by name; it is never described instead of run, and never sent
    // to a native route.
    if let Some(ga) = super::substrate::binding()? {
        return super::substrate::execute_mcp(&ga, request, session).await.map(Some);
    }
    if !routed() {
        return Ok(None);
    }
    execute_tool_routed(request, session, endpoint).await.map(Some)
}

async fn execute_tool_routed(
    request: &DesktopToolRequest,
    session: Option<&str>,
    endpoint: &str,
) -> Result<serde_json::Value> {
    match request {
        DesktopToolRequest::Shared(shared) => execute_routed(shared, session, endpoint).await,
        DesktopToolRequest::Windows(windows) => list_windows_value(windows).await,
    }
}

/// Whether a routed (non-describe-only) execution path is configured.
fn routed() -> bool {
    #[cfg(target_os = "macos")]
    {
        // `selected()` rather than `active()`: when the backend was asked for
        // but the image is missing, the caller must see that error rather than
        // a description of the request it thought it was running.
        return super::macos_isolated::selected();
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

async fn execute_routed(
    request: &DesktopRequest,
    session: Option<&str>,
    endpoint: &str,
) -> Result<serde_json::Value> {
    // Handled here as well as in [`execute_tool`] so this function answers the
    // same way whichever entry point reaches it — and so the catch-all below
    // keeps saying something true about the variants that really are refused.
    if let Some(value) = execute_remote_view(request)? {
        return Ok(value);
    }
    match request {
        DesktopRequest::GetTree { app, max_depth } => {
            let tree = super::provider::fetch_tree(
                session,
                false,
                endpoint,
                app.as_deref(),
                max_depth.unwrap_or(DEFAULT_MAX_DEPTH),
            )
            .await?;
            Ok(serde_json::to_value(tree)?)
        }

        DesktopRequest::FindElements {
            role,
            name,
            state,
            app,
        } => {
            let tree = super::provider::fetch_tree(
                session,
                false,
                endpoint,
                app.as_deref(),
                DEFAULT_MAX_DEPTH,
            )
            .await?;
            let filter = super::elements::ElementFilter::from_args(
                role.as_deref(),
                name.as_deref(),
                state.as_deref(),
            );
            let matches = super::elements::find_matching_nodes(&tree, &filter);
            Ok(serde_json::to_value(matches)?)
        }

        DesktopRequest::GetElement { path } => {
            let tree =
                super::provider::fetch_tree(session, false, endpoint, None, DEFAULT_MAX_DEPTH)
                    .await?;
            let node = super::elements::get_node_by_path(&tree, path)
                .ok_or_else(|| anyhow::anyhow!("no element at path {path}"))?;
            Ok(serde_json::to_value(node)?)
        }

        DesktopRequest::GetText { path } => {
            let tree =
                super::provider::fetch_tree(session, false, endpoint, None, DEFAULT_MAX_DEPTH)
                    .await?;
            let node = super::elements::get_node_by_path(&tree, path)
                .ok_or_else(|| anyhow::anyhow!("no element at path {path}"))?;
            Ok(serde_json::json!({
                "path": path,
                "text": super::elements::get_node_text(node),
            }))
        }

        DesktopRequest::DoAction {
            path,
            action,
            value,
        } => {
            super::provider::perform_action(
                session,
                false,
                endpoint,
                None,
                path,
                action,
                value.as_deref(),
            )
            .await?;
            Ok(ok_payload(&[
                ("path", path.as_str()),
                ("action", action.as_str()),
            ]))
        }

        DesktopRequest::Focus { path } => {
            super::provider::focus_element(session, false, endpoint, None, path).await?;
            Ok(ok_payload(&[("path", path.as_str()), ("action", "focus")]))
        }

        DesktopRequest::Type { text, .. } => {
            super::provider::type_text(text).await?;
            Ok(ok_payload(&[("action", "type"), ("text", text.as_str())]))
        }

        DesktopRequest::Key { key } => {
            super::provider::press_key(key).await?;
            Ok(ok_payload(&[("action", "key"), ("key", key.as_str())]))
        }

        DesktopRequest::Click { x, y, button, .. } => {
            let button = button.as_deref().unwrap_or("left");
            super::provider::click_at(*x, *y, button).await?;
            Ok(serde_json::json!({
                "ok": true, "action": "click", "x": x, "y": y, "button": button
            }))
        }

        DesktopRequest::ListApps => list_apps_value().await,

        // Everything else is still described rather than run. `other` is a
        // catch-all: of [`DesktopRequest`]'s 27 variants the ten above plus the
        // three remote-view verbs taken by [`execute_remote_view`] are executed,
        // and the remaining fourteen land here, so a variant added tomorrow is
        // refused *at run time*, by name, and not at compile time.
        //
        // Nothing in the type system holds that refusal shut, either. A
        // catch-all that answered `Ok(json!({}))` would compile exactly as
        // well and would turn every unexecuted verb into a well-formed empty
        // success — the M0.d failure shape. The fail-closed property is held by
        // `unimplemented_variants_still_fail_closed`, which asserts on the
        // returned error rather than on the build, and that is precisely why
        // that test exists.
        //
        // The match in [`execute_tool_routed`] is written the opposite way on
        // purpose, and the distinction is worth keeping straight:
        // [`DesktopToolRequest`] has no catch-all there, so *its* compile-error
        // claim is real — deleting the `Windows` arm yields `error[E0004]:
        // non-exhaustive patterns`. That enum has two arms and every one of
        // them is executed; this one has fourteen refusals whose message is
        // identical but for the verb's name, and spelling them out would buy no
        // enforcement this comment could point at.
        other => anyhow::bail!(
            "the MCP server does not yet execute {} through the isolated session; \
             it is reachable through the CLI",
            request_name(other),
        ),
    }
}

// ---------------------------------------------------------------------------
// The session-scoped remote-view verbs (Computer-Use M2.e)
// ---------------------------------------------------------------------------

/// Run one of `desktop_remote_view_{start,stop,status}`, or answer `None` for
/// every other request.
///
/// # Why these three run before the `routed()` gate
///
/// [`routed`] asks whether a macOS *isolated executor session* is selected,
/// because that is what every verb above needs in order to reach a desktop. The
/// remote-view verbs need no such thing: they spawn a detached host process and
/// write a `remote-view-<session_id>.json` registry entry in the `ah` process
/// itself, exactly as the CLI verb does, on every platform. Putting them behind
/// the gate would leave the three tools describe-only on Linux — where
/// `RemoteViewProvider::Wayvnc` is the provider and where these verbs work —
/// which would make the cross-platform claim that justifies their place in
/// [`DesktopRequest`] false in the one file that could act on it.
///
/// # How the session key is enforced here
///
/// It is not defaulted, and in particular it is *not* defaulted to the MCP
/// server's own `--session`: that argument never reaches this function, which
/// is why it takes no `session` parameter at all. The key comes from the
/// request, and the request cannot carry a blank one — `mcp_tools`'
/// `remote_view_session` refuses it at the boundary. What remains is the same
/// resolution the CLI verb does: [`session_remote_view::resolve_session_key`]
/// turns a session *name* into its canonical `sessionId` against the desktop
/// registry, and refuses an id the registry has never heard of.
fn execute_remote_view(request: &DesktopRequest) -> Result<Option<serde_json::Value>> {
    use super::session_remote_view as verb;

    let value = match request {
        DesktopRequest::RemoteViewStart {
            session,
            provider,
            server_endpoint,
            access_token,
            web_client_url,
        } => {
            let session_id = verb::resolve_session_key(Some(session))?;
            let config = RemoteViewConfig {
                // The CLI flag's `default_value = "rustdesk"`, spelled once more
                // here because an MCP client omitting `provider` is the same
                // request as a CLI caller omitting `--provider`.
                provider: provider.clone().unwrap_or(RemoteViewProvider::Rustdesk),
                server_endpoint: server_endpoint.clone(),
                host_id: verb::host_id_for_session(&session_id),
                access_token: access_token.clone(),
                web_client_url: web_client_url.clone(),
            };
            verb::start_payload(&verb::start_surface(&session_id, &config)?)?
        }

        DesktopRequest::RemoteViewStop { session } => {
            let session_id = verb::resolve_session_key(Some(session))?;
            verb::stop_payload(&session_id)?
        }

        DesktopRequest::RemoteViewStatus { session } => {
            let session_id = verb::resolve_session_key(Some(session))?;
            verb::status_payload(&session_id, verb::surface_state(&session_id)?.as_ref())
        }

        _ => return Ok(None),
    };
    Ok(Some(value))
}

// ---------------------------------------------------------------------------
// The two macOS listings
// ---------------------------------------------------------------------------
//
// Kept as functions rather than as `#[cfg]` blocks inside the match, so the
// arms above stay one line each and which verbs are executed — as against
// which ones fall through to the bail arm — stays readable at a glance. Both go
// through [`super::provider`], for the reason the module docs give: the CLI
// verb and the MCP tool have to be the *same* code path, not two that agree
// today.
//
// The non-macOS bodies are not dead code even though [`routed`] is false off
// macOS — they are what keeps the match arms platform-free. Each names the
// missing *route*, not a missing verb: `ah desktop windows` has no
// implementation off macOS at all, while `ah desktop list-apps` does work on
// Linux through `run_linux` — just never through this executor, which only
// runs once `routed()` is true.

/// `desktop_list_apps`, executed.
#[cfg(target_os = "macos")]
async fn list_apps_value() -> Result<serde_json::Value> {
    Ok(serde_json::to_value(super::provider::list_apps().await?)?)
}

#[cfg(not(target_os = "macos"))]
async fn list_apps_value() -> Result<serde_json::Value> {
    anyhow::bail!(
        "`desktop_list_apps` executes through the macOS isolated session; \
         this platform has no such route"
    )
}

/// `desktop_windows`, executed — with all three of the CLI verb's filters.
#[cfg(target_os = "macos")]
async fn list_windows_value(request: &WindowsToolRequest) -> Result<serde_json::Value> {
    let windows = super::provider::list_windows(
        request.app.as_deref(),
        request.focused,
        request.workspace.as_deref(),
    )
    .await?;
    Ok(serde_json::to_value(windows)?)
}

#[cfg(not(target_os = "macos"))]
async fn list_windows_value(request: &WindowsToolRequest) -> Result<serde_json::Value> {
    let _ = request;
    anyhow::bail!(
        "`desktop_windows` is implemented for macOS; on Linux use \
         `desktop_find_elements` with role `frame` against the session's accessibility tree"
    )
}

fn ok_payload(fields: &[(&str, &str)]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("ok".into(), serde_json::Value::Bool(true));
    for (key, value) in fields {
        map.insert((*key).into(), serde_json::Value::String((*value).into()));
    }
    serde_json::Value::Object(map)
}

/// The request's externally visible name, for error messages.
///
/// This is the MCP tool name, straight from the request enum's own
/// [`DesktopRequest::mcp_tool_name`], and it is deliberately *not* recovered
/// from the serialized form: that spelling read the tag as `"type"` while
/// [`DesktopRequest`] is tagged `"command"`, so every refusal degraded to the
/// anonymous "this request" and the arm's whole point — naming the verb it
/// declined to run — was silently lost. The enum's own method cannot drift from
/// the enum.
fn request_name(request: &DesktopRequest) -> &'static str {
    request.mcp_tool_name()
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // skip reasons go to the test runner's stderr, not a log
mod tests {
    use super::*;

    const ENDPOINT: &str = "http://127.0.0.1:4723";

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn describe_only_when_no_isolated_route_is_selected() {
        // The native posture (GuiAssert, the Linux default, always runs).
        super::super::substrate::select_native_for_tests();
        // The default posture on every platform and in CI: the server must not
        // start driving a desktop just because a tool was called.
        let request = DesktopToolRequest::Shared(DesktopRequest::GetTree {
            app: Some("firefox".into()),
            max_depth: None,
        });
        let result = execute_tool(&request, None, ENDPOINT).await.unwrap();
        assert!(
            result.is_none(),
            "tools/call must stay describe-only without an isolated route, got {result:?}"
        );
    }

    /// The same for the macOS-local tool: adding `desktop_windows` must not
    /// have added a verb that runs where every other one describes.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn desktop_windows_is_describe_only_without_an_isolated_route() {
        super::super::substrate::select_native_for_tests();
        let request = DesktopToolRequest::Windows(WindowsToolRequest {
            app: None,
            focused: false,
            workspace: None,
        });
        let result = execute_tool(&request, None, ENDPOINT).await.unwrap();
        assert!(
            result.is_none(),
            "desktop_windows must stay describe-only without an isolated route, got {result:?}"
        );
    }

    /// The refusal names the verb, rather than saying "this request".
    ///
    /// Asserted against the *actual* tool name and not merely against
    /// non-emptiness: the previous spelling of [`request_name`] looked for a
    /// `"type"` tag on a `"command"`-tagged enum, so it always fell through to
    /// its "this request" placeholder — non-empty, and useless. A non-emptiness
    /// assertion could not see that, and did not.
    #[test]
    #[serial_test::parallel(env)]
    fn unexecuted_variants_are_named_rather_than_silently_succeeding() {
        let request = DesktopRequest::Scroll {
            x: None,
            y: None,
            direction: "down".into(),
            amount: 3,
        };
        assert_eq!(request_name(&request), "desktop_scroll");
    }

    /// The bail arm must still *fail closed*.
    ///
    /// This test *is* the enforcement the arm's comment points at, which is why
    /// it is worth one of its own. The arm is already a catch-all; the only
    /// thing keeping a still-unexecuted verb from becoming a silently
    /// successful no-op is that the catch-all bails rather than answering
    /// `Ok(json!({}))`, and that edit compiles perfectly. So the check is on
    /// the returned *error* — the compiler has nothing to say here.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unimplemented_variants_still_fail_closed() {
        let request = DesktopRequest::Scroll {
            x: None,
            y: None,
            direction: "down".into(),
            amount: 3,
        };
        let err = execute_routed(&request, None, ENDPOINT)
            .await
            .expect_err("an unexecuted variant must be an error, never an empty success");
        let message = format!("{err:#}");
        assert!(
            message.contains("does not yet execute") && message.contains("desktop_scroll"),
            "the refusal must name the verb it did not run, got {message}"
        );
    }

    // -----------------------------------------------------------------
    // Computer-Use M3.c — the two listings, executed rather than named.
    //
    // These call `execute_routed`/`execute_tool_routed` directly: `routed()` is
    // false on this host (no isolated backend is selected), and the point of
    // the test is the *dispatch inside the match*, not the gate in front of it.
    //
    // On the host the provider then falls through to the local macOS
    // substrate — `lsappinfo` for the applications, which needs no TCC grant
    // and is read-only, and `AXUIElement` for the windows, which does. The
    // window assertion is therefore written to accept the ungranted outcome by
    // name; what it will not accept is the executor declining to run the verb.
    // -----------------------------------------------------------------

    /// `desktop_list_apps` is executed, not named.
    ///
    /// Revert the `DesktopRequest::ListApps` arm and the request falls to the
    /// bail arm, whose message this asserts against.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn list_apps_is_executed_rather_than_named() {
        let value = execute_routed(&DesktopRequest::ListApps, None, ENDPOINT)
            .await
            .expect("desktop_list_apps must run through the provider");
        let apps = value
            .as_array()
            .unwrap_or_else(|| panic!("desktop_list_apps must answer with a listing, got {value}"));
        // Non-vacuous: this test process is itself talking to a Mac that is
        // running applications, and every entry must carry the Launch Services
        // shape the CLI verb prints.
        assert!(
            !apps.is_empty(),
            "the host is running applications; an empty listing means the verb measured nothing"
        );
        for app in apps {
            assert!(
                app.get("name").and_then(|n| n.as_str()).is_some(),
                "each entry must carry MacAppSummary's name, got {app}"
            );
            assert!(
                app.get("pid").and_then(|p| p.as_i64()).is_some(),
                "each entry must carry MacAppSummary's pid, got {app}"
            );
        }
    }

    /// The MCP payload for `desktop_list_apps` is the CLI verb's payload.
    ///
    /// Not a tautology as long as they are separate call sites: this is the
    /// same property `e2e_macos_isolated_session_cli_and_mcp_contract_match`
    /// measures for the tree, at the only level a host without a guest can
    /// measure it. A second implementation in `mcp_exec` — one that dropped a
    /// field, or read Launch Services itself — fails here.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn list_apps_through_mcp_matches_the_cli_provider_call() {
        // The MCP read is *bracketed* by two CLI reads, and the bracketing pair
        // must agree before the comparison is believed.
        //
        // Applications come and go on a live Mac, so this comparison is only
        // ever true of a moment, and the measurement has to show that the
        // moment held. Settling two CLI reads *before* the MCP read does not
        // show that: it says nothing about the interval the MCP read actually
        // lands in, so an application launched after the settled pair is
        // reported as a CLI/MCP parity failure even though the two entry points
        // are identical. Bracketing closes exactly that interval — if the CLI
        // reads on either side of the MCP read agree, the desktop did not move
        // across the MCP read, and the three payloads are comparable.
        //
        // A disagreeing bracket is a desktop that changed *during* the
        // measurement, so the whole triple is retried rather than failed. The
        // retries are bounded, and exhausting them panics: a parity test that
        // gives up must never report success.
        const ATTEMPTS: usize = 20;

        async fn cli_read() -> serde_json::Value {
            serde_json::to_value(super::super::provider::list_apps().await.unwrap()).unwrap()
        }

        for _ in 0..ATTEMPTS {
            let before = cli_read().await;
            let mcp = execute_routed(&DesktopRequest::ListApps, None, ENDPOINT).await.unwrap();
            let after = cli_read().await;

            if before != after {
                // The desktop moved while the MCP read was being taken; this
                // triple measured two different desktops, not two entry points.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }

            assert_eq!(
                mcp, before,
                "the MCP payload and the CLI verb's payload must be the same object"
            );
            return;
        }

        // Reported rather than passed: a desktop that never holds still long
        // enough to be measured is a fact about this measurement, not a licence
        // to skip the comparison silently.
        panic!(
            "the host's application list changed across the MCP read on all {ATTEMPTS} attempts, \
             so the two entry points were never compared against the same desktop"
        );
    }

    /// `desktop_windows` reaches the provider, filters and all.
    ///
    /// The host has no Accessibility grant for a `cargo test` binary and this
    /// test deliberately does not ask for one, so the successful outcome is not
    /// guaranteed here. Both admissible outcomes are named: a listing, or the
    /// substrate's own refusal. What is *not* admissible is an executor that
    /// declined the verb — which is what a `desktop_windows` wired to nothing
    /// would produce.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn desktop_windows_reaches_the_macos_substrate() {
        let request = DesktopToolRequest::Windows(WindowsToolRequest {
            app: None,
            focused: false,
            workspace: None,
        });
        match execute_tool_routed(&request, None, ENDPOINT).await {
            Ok(value) => assert!(
                value.is_array(),
                "desktop_windows must answer with a listing, got {value}"
            ),
            Err(err) => {
                let message = format!("{err:#}");
                assert!(
                    message.contains("Accessibility permission is not granted"),
                    "the only admissible failure here is the substrate's own TCC refusal, \
                     got {message}"
                );
            }
        }
    }

    /// The MCP payload for `desktop_windows` is the CLI verb's payload.
    ///
    /// The companion to the `list_apps` comparison above, and the same
    /// discipline: the MCP read is bracketed by two CLI reads that must agree.
    /// A window list is the more volatile of the two — titles change as
    /// documents are edited, bounds change as windows are dragged, `focused`
    /// flips whenever attention moves — so the interval the MCP read lands in
    /// is exactly where a spurious difference comes from, and that is the
    /// interval a bracket closes and a pre-settled pair does not.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn windows_through_mcp_matches_the_cli_provider_call() {
        type Listing = Result<Vec<super::super::macos_substrate::WindowInfo>, String>;

        // Both sides are compared as a `Result`, so "one entry point answered
        // and the other refused" is a difference this reports rather than one
        // it hides.
        async fn cli_read() -> Listing {
            super::super::provider::list_windows(None, false, None)
                .await
                .map_err(|e| format!("{e:#}"))
        }

        async fn mcp_read() -> Listing {
            let request = DesktopToolRequest::Windows(WindowsToolRequest {
                app: None,
                focused: false,
                workspace: None,
            });
            match execute_tool_routed(&request, None, ENDPOINT).await {
                Ok(value) => Ok(serde_json::from_value(value)
                    .expect("the MCP payload must deserialize as the CLI verb's own listing type")),
                Err(err) => Err(format!("{err:#}")),
            }
        }

        const ATTEMPTS: usize = 20;
        for _ in 0..ATTEMPTS {
            let before = cli_read().await;
            let mcp = mcp_read().await;
            let after = cli_read().await;

            if before != after {
                // A window moved, a title changed or focus shifted while the
                // MCP read was being taken. Retry the whole triple: this one
                // measured two different desktops, not two entry points.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }

            assert_eq!(
                mcp, before,
                "the MCP payload and the CLI verb's payload must be the same object"
            );
            return;
        }

        panic!(
            "the host's window list changed across the MCP read on all {ATTEMPTS} attempts, \
             so the two entry points were never compared against the same desktop"
        );
    }

    /// The filters are not dropped between the tool request and the provider.
    ///
    /// Asked for an application that cannot exist, the verb must answer with an
    /// *empty* listing rather than the whole desktop's windows. Skipped by its
    /// own admissible-refusal arm when the host has no Accessibility grant, for
    /// the reason the test above states.
    ///
    /// The unfiltered listing is read first and required to be non-empty. That
    /// is this test's non-vacuity precondition — "narrowed to nothing" says
    /// nothing about the filter on a host that was showing nothing to begin
    /// with — and it is the same precondition the two filter tests below hold.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn desktop_windows_applies_the_app_filter_it_was_given() {
        let Some(all) = settled_unfiltered_listing().await else {
            return;
        };
        if all.is_empty() {
            eprintln!(
                "skipped: this host is showing no windows at all, so narrowing to nothing \
                 proves nothing about the --app filter"
            );
            return;
        }

        let Some(filtered) = windows_through_mcp(WindowsToolRequest {
            app: Some("ah-no-such-application-1f4c9d".into()),
            focused: false,
            workspace: None,
        })
        .await
        else {
            return;
        };

        assert!(
            filtered.is_empty(),
            "a filter for an application that does not exist must narrow to nothing; got {} \
             of the host's {} windows back: {filtered:?}",
            filtered.len(),
            all.len()
        );
    }

    /// One window listing, read through the MCP executor.
    ///
    /// `None` is the host's own Accessibility refusal — the one non-answer the
    /// three filter tests accept, for the reason
    /// `desktop_windows_reaches_the_macos_substrate` states. Anything else is a
    /// failure: an executor that declined the verb, or a payload that is not a
    /// listing, is what a `desktop_windows` wired to nothing would produce.
    #[cfg(target_os = "macos")]
    async fn windows_through_mcp(request: WindowsToolRequest) -> Option<Vec<serde_json::Value>> {
        match execute_tool_routed(&DesktopToolRequest::Windows(request), None, ENDPOINT).await {
            Ok(value) => Some(
                value
                    .as_array()
                    .unwrap_or_else(|| {
                        panic!("desktop_windows must answer with a listing, got {value}")
                    })
                    .clone(),
            ),
            Err(err) => {
                let message = format!("{err:#}");
                assert!(
                    message.contains("Accessibility permission is not granted"),
                    "the only admissible failure here is the substrate's own TCC refusal, \
                     got {message}"
                );
                eprintln!("skipped: {message}");
                None
            }
        }
    }

    /// The unfiltered listing, polled until two consecutive reads agree.
    ///
    /// The three filter tests assert on properties of the *filtered* listing,
    /// which is a single read and so cannot race. This is needed only for their
    /// non-vacuity preconditions — "the host is showing a window this filter
    /// has to drop" — and there a window closing between two reads must not be
    /// allowed to masquerade as a filter that stopped working. Settling is
    /// enough *here*, unlike in
    /// `windows_through_mcp_matches_the_cli_provider_call`, which had to be
    /// rewritten to bracket: that test compares two payloads and so needs the
    /// desktop shown not to have moved between them, whereas this one only
    /// needs one recent read to be representative enough to state a
    /// precondition on. The discipline about the failure is the same: a list
    /// that never settles is reported, not quietly passed.
    #[cfg(target_os = "macos")]
    async fn settled_unfiltered_listing() -> Option<Vec<serde_json::Value>> {
        let unfiltered = || WindowsToolRequest {
            app: None,
            focused: false,
            workspace: None,
        };
        let mut previous: Option<Vec<serde_json::Value>> = None;
        for _ in 0..8 {
            let current = windows_through_mcp(unfiltered()).await?;
            if previous.as_ref() == Some(&current) {
                return Some(current);
            }
            previous = Some(current);
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        panic!("the host's window list never settled across two consecutive reads");
    }

    /// `--focused` is not dropped between the tool request and the provider.
    ///
    /// The companion to the `--app` test above, and it has to be written
    /// differently: there is no "focus state that cannot exist" to ask for, so
    /// the filter is measured by what it leaves behind rather than by narrowing
    /// to nothing. Every surviving entry must be focused — which is false the
    /// moment the flag stops reaching `provider::list_windows`, since the
    /// unfiltered listing is then returned whole and a Mac showing more than
    /// one window has unfocused ones in it.
    ///
    /// That last clause is the test's non-vacuity precondition, so it is
    /// checked rather than assumed: a host whose every window were focused
    /// would pass this test no matter what the filter did. It is a *skip* and
    /// not a failure, in the same shape as the TCC-refusal arm above it — the
    /// operator's window layout is a condition this test cannot run under, not
    /// a defect in the code it is measuring.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn desktop_windows_applies_the_focused_filter_it_was_given() {
        let Some(all) = settled_unfiltered_listing().await else {
            return;
        };
        if !all.iter().any(|window| window["focused"] == serde_json::Value::Bool(false)) {
            eprintln!(
                "skipped: this host is showing no unfocused window, so nothing here can tell \
                 a working --focused filter from a dropped one; got {all:?}"
            );
            return;
        }

        let Some(focused) = windows_through_mcp(WindowsToolRequest {
            app: None,
            focused: true,
            workspace: None,
        })
        .await
        else {
            return;
        };

        for window in &focused {
            assert_eq!(
                window.get("focused").and_then(serde_json::Value::as_bool),
                Some(true),
                "--focused must leave only focused windows, got {window}"
            );
        }
        // Not `focused.len() == 1`, and not a comparison against `all.len()`:
        // windows open and close while a test runs, and a count is the one
        // property of a live desktop that cannot be asserted without flaking.
        assert!(
            focused.len() <= all.len(),
            "a filter cannot produce more windows than the unfiltered read, got {} against {}",
            focused.len(),
            all.len()
        );
    }

    // -----------------------------------------------------------------
    // Computer-Use M2.e — the session-scoped remote-view verbs, executed.
    //
    // These are the MCP half of M2.e's "public CLI *and MCP* surfaces"
    // deliverable, and what they have to establish is two things at once: that
    // the tools *run* rather than describe, and that running them cannot reach
    // a surface the caller did not name. Both are measured against real host
    // processes through the same registry the CLI verb writes — the fake host
    // stands in for `rustdesk`, which cannot exist on Darwin at all (see
    // `rustdesk_provider`'s module docs).
    // -----------------------------------------------------------------

    /// Drive one of the async entry points from a synchronous test.
    ///
    /// The remote-view path is synchronous throughout, so there is nothing to
    /// wait on; a current-thread runtime keeps these tests plain `#[test]`s and
    /// lets `serial_test` guard the process-wide environment variables the
    /// registry guards set without any async/attribute-ordering question.
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(future)
    }

    /// Register a desktop session for `resolve_session_key` to resolve,
    /// standing this test process in for the session host.
    #[cfg(unix)]
    fn register_desktop_session(id: &str, name: Option<&str>) {
        use ah_automation_sessions::{EntityKind, NewEntity, Registry, read_process_info};

        let pid = std::process::id();
        let start_time = read_process_info(pid)
            .ok()
            .flatten()
            .map(|info| info.start_time)
            .expect("own process info");
        Registry::open(EntityKind::Desktop)
            .expect("desktop registry")
            .register(NewEntity {
                id: id.to_string(),
                name: name.map(str::to_string),
                profile: "local".to_string(),
                pid,
                pid_start_time: start_time,
                owner_pid: pid,
                owner_pid_start_time: start_time,
                rpc_endpoint: None,
                idle_timeout: std::time::Duration::from_secs(600),
            })
            .expect("register the desktop session");
    }

    /// The three tools execute with **no** isolated route selected.
    ///
    /// Every other tool in this module is describe-only until
    /// `macos_isolated::selected()` is true, and gating these three the same way
    /// would have left them describe-only on Linux — where `wayvnc` is the
    /// provider and where the verbs work. The `routed()` precondition is
    /// asserted rather than assumed, because if a future edit made it true on
    /// this host the test would be measuring the ordinary routed path and
    /// claiming something it had not shown.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn the_remote_view_verbs_run_without_an_isolated_route() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{RegistryDirGuard, SessionsDirGuard};

        let _surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        assert!(
            !routed(),
            "this test measures the un-routed path; with a route selected it proves nothing"
        );
        register_desktop_session("d-unrouted", None);

        let request = DesktopToolRequest::Shared(DesktopRequest::RemoteViewStatus {
            session: "d-unrouted".into(),
        });
        let value = block_on(execute_tool(&request, None, ENDPOINT))
            .expect("the status verb must run")
            .expect(
                "the remote-view tools must execute rather than describe: gating them on the \
                 isolated route would make them inert on Linux, where wayvnc is the provider",
            );
        assert_eq!(
            value,
            serde_json::json!({ "sessionId": "d-unrouted", "state": "disconnected" }),
            "a session with no surface must be reported, not treated as an error"
        );
    }

    /// Start, status and stop through MCP, against a real host process — and
    /// the payloads are the CLI verb's own.
    ///
    /// The comparison is against `session_remote_view`'s payload functions,
    /// which are what `SurfaceStatusArgs::run --json` prints. That is the same
    /// property `list_apps_through_mcp_matches_the_cli_provider_call` measures
    /// for the listings, and it is not a tautology while they are separate call
    /// sites: an `mcp_exec` that built its own status object — dropping `pids`,
    /// or answering `null` instead of the explicit disconnected shape — fails
    /// here.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn the_remote_view_payloads_are_the_cli_verbs_own() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, SessionsDirGuard, child_exited, write_fake_host,
        };
        use super::super::session_remote_view as verb;

        let _surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));
        register_desktop_session("d-parity", None);

        let started = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStart {
                session: "d-parity".into(),
                provider: None,
                server_endpoint: "relay.example.com:21116".into(),
                access_token: None,
                web_client_url: None,
            }),
            None,
            ENDPOINT,
        ))
        .expect("the start verb must run")
        .expect("the start verb must execute rather than describe");

        // A real host, not a registered claim about one: the PID has to be live
        // and non-sentinel, which is exactly what the retired stub could not do.
        let entry = verb::surface_state("d-parity").unwrap().expect("a registered surface");
        let pid = *entry.pids.first().expect("a host PID");
        assert!(pid > 1, "sentinel PID {pid} — nothing was launched");
        assert_eq!(
            started,
            verb::start_payload(&entry).unwrap(),
            "the MCP start payload and the CLI verb's payload must be the same object"
        );
        // The provider defaulted to RustDesk, as the CLI flag does.
        assert_eq!(started["provider"], serde_json::json!("rustdesk"));

        let status = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStatus {
                session: "d-parity".into(),
            }),
            None,
            ENDPOINT,
        ))
        .unwrap()
        .expect("the status verb must execute");
        assert_eq!(
            status,
            verb::status_payload(
                "d-parity",
                verb::surface_state("d-parity").unwrap().as_ref()
            ),
            "the MCP status payload and the CLI verb's payload must be the same object"
        );

        let stopped = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStop {
                session: "d-parity".into(),
            }),
            None,
            ENDPOINT,
        ))
        .unwrap()
        .expect("the stop verb must execute");
        assert_eq!(
            stopped,
            serde_json::json!({ "sessionId": "d-parity", "stopped": true })
        );
        assert!(
            child_exited(pid),
            "the MCP stop left the host {pid} running: it would be a live remote-control \
             surface with no way left to reach it"
        );
        assert!(verb::surface_state("d-parity").unwrap().is_none());
    }

    /// A session *name* resolves to its canonical `sessionId`, because the MCP
    /// path goes through `resolve_session_key` rather than treating the
    /// caller's string as the registry key. Two nicknames aliasing one surface —
    /// or one surface reachable under two keys — is the collision the keyed
    /// registry exists to prevent, and skipping the resolution is the cheapest
    /// way to reintroduce it.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn a_session_nickname_resolves_to_its_id_through_mcp() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{RegistryDirGuard, SessionsDirGuard};

        let _surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        register_desktop_session("d-canonical", Some("my-desk"));

        let value = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStatus {
                session: "my-desk".into(),
            }),
            None,
            ENDPOINT,
        ))
        .unwrap()
        .expect("the status verb must execute");
        assert_eq!(
            value,
            serde_json::json!({ "sessionId": "d-canonical", "state": "disconnected" }),
            "the nickname must be resolved to the canonical session id"
        );
    }

    /// The MCP server's own `--session` is never allowed to stand in for the
    /// request's.
    ///
    /// This is the property that keeps three tools from becoming the global
    /// `/remote-view` again by the back door: an ambient default is an ambient
    /// default whether it comes from a state file, an environment variable or
    /// the server's command line. Both directions are measured — a request that
    /// names a *different* session acts on that one, and a request that names an
    /// unknown session fails rather than falling back to the server's perfectly
    /// valid one.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn the_servers_own_session_never_substitutes_for_the_requests() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, SessionsDirGuard, child_exited, write_fake_host,
        };
        use super::super::session_remote_view as verb;
        use ah_domain_types::remote_view::RemoteViewConfig;

        let _surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));
        register_desktop_session("d-server", None);
        register_desktop_session("d-caller", None);

        // Only the server's session has a surface. If the server's `--session`
        // leaked into the request, the caller's status would report it.
        let server_surface = verb::start_surface(
            "d-server",
            &RemoteViewConfig {
                provider: RemoteViewProvider::Rustdesk,
                server_endpoint: "relay.example.com:21116".into(),
                host_id: verb::host_id_for_session("d-server"),
                access_token: None,
                web_client_url: None,
            },
        )
        .expect("the server session's surface");
        let server_pid = *server_surface.pids.first().expect("a host PID");

        let value = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStatus {
                session: "d-caller".into(),
            }),
            Some("d-server"),
            ENDPOINT,
        ))
        .unwrap()
        .expect("the status verb must execute");
        assert_eq!(
            value,
            serde_json::json!({ "sessionId": "d-caller", "state": "disconnected" }),
            "the request named d-caller; the server's --session must not have answered for it"
        );

        // And an unknown session is refused rather than defaulted, even though
        // the server is holding a session that would have resolved.
        let err = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStop {
                session: "d-never-registered".into(),
            }),
            Some("d-server"),
            ENDPOINT,
        ))
        .expect_err("an unknown session must be refused, not replaced by the server's");
        let message = format!("{err:#}");
        assert!(
            message.contains("d-never-registered"),
            "the refusal must name the session it could not find, got {message}"
        );
        assert_eq!(
            verb::surface_state("d-server").unwrap().map(|e| e.pids),
            Some(vec![server_pid]),
            "the refused stop reached the server's surface instead of failing"
        );

        // Cleanup: the server's host is deliberately still running.
        assert!(verb::stop_surface("d-server").unwrap());
        assert!(child_exited(server_pid), "leaked host {server_pid}");
    }

    /// `--workspace` is not dropped between the tool request and the provider.
    ///
    /// Same shape as the `--app` test, for the same reason it works there: the
    /// filter keeps windows whose document or title *contains* the given
    /// string, so a string no window can contain must narrow the listing to
    /// nothing, while the unfiltered read — required to be non-empty here,
    /// since an empty desktop would make "narrowed to nothing" vacuous, and
    /// skipped with its reason when it is not — does not.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn desktop_windows_applies_the_workspace_filter_it_was_given() {
        const IMPOSSIBLE: &str = "/ah-no-such-workspace-6b1e02d4/never";

        let Some(all) = settled_unfiltered_listing().await else {
            return;
        };
        if all.is_empty() {
            eprintln!(
                "skipped: this host is showing no windows at all, so narrowing to nothing \
                 proves nothing about the --workspace filter"
            );
            return;
        }

        let Some(filtered) = windows_through_mcp(WindowsToolRequest {
            app: None,
            focused: false,
            workspace: Some(IMPOSSIBLE.into()),
        })
        .await
        else {
            return;
        };

        assert!(
            filtered.is_empty(),
            "a workspace no window's document or title can contain must narrow to nothing; \
             got {} of the host's {} windows back: {filtered:?}",
            filtered.len(),
            all.len()
        );
    }
}
