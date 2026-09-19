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
//! present* ([`super::macos_isolated::active`]). Everywhere else the server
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
        // catch-all: of [`DesktopRequest`]'s 24 variants the ten above are
        // executed and the remaining fourteen land here, so a variant added
        // tomorrow is refused *at run time*, by name, and not at compile time.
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
    async fn describe_only_when_no_isolated_route_is_selected() {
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
    async fn desktop_windows_is_describe_only_without_an_isolated_route() {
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
