// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Execution of MCP `tools/call` requests (Computer-Use **M3.c**, deliverable 3).
//!
//! # What the server runs, and what it refuses
//!
//! The MCP server is a process of its own. It holds no desktop grant and no
//! capability, so it must not perform desktop input or observation itself:
//! the daemon performs those verbs (`specs/CLI/desktop.md`, "Daemon-mediated
//! execution on macOS"; decision D7). The server therefore never runs a
//! desktop verb in-process. When an isolated executor route is selected,
//! [`execute_tool`] refuses each such verb by name with the stable code
//! `route-through-daemon-required`. Routing the verb through the daemon's client
//! path, with the same capability classes, is the open GA7 item.
//!
//! The session-scoped remote-view verbs manage host-side processes and send no
//! desktop input, so they run ahead of that gate. See [`execute_remote_view`].
//!
//! [`execute_tool`] therefore returns:
//!
//! * `Ok(Some(value))`: the verb is a remote-view verb, or a GuiAssert binding
//!   answered it; `value` is its payload;
//! * `Ok(None)`: no route is selected, so the caller should describe the
//!   request;
//! * `Err(_)`: a route is selected and the verb would have run in this process.
//!   The refusal is a JSON-RPC error, never a plausible-looking echo.

use ah_core::desktop_input::CODE_ROUTE_THROUGH_DAEMON_REQUIRED;
use ah_domain_types::desktop_requests::DesktopRequest;
use ah_domain_types::remote_view::{RemoteViewConfig, RemoteViewProvider};
use anyhow::{Result, anyhow, bail};

use super::mcp_tools::DesktopToolRequest;

/// Run `request` if a route is available. See the module docs for the meaning
/// of each outcome.
pub async fn execute_tool(
    request: &DesktopToolRequest,
    session: Option<&str>,
) -> Result<Option<serde_json::Value>> {
    // The remote-view verbs run *ahead of* the `routed()` gate, and deliberately
    // so: see [`execute_remote_view`].
    if let DesktopToolRequest::Shared(shared) = request {
        if let Some(value) = execute_remote_view(shared, session)? {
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
    refuse_if_routed(tool_name(request), routed())?;
    Ok(None)
}

/// Refuses the verb `tool` when an isolated route is selected.
///
/// Split out of [`execute_tool`] so the refusal is testable on every platform:
/// [`routed`] is always false off macOS, so the refusal itself would otherwise
/// be unreachable in the Linux test run.
fn refuse_if_routed(tool: &str, route_selected: bool) -> Result<()> {
    if route_selected {
        return Err(route_through_daemon_required(tool));
    }
    Ok(())
}

/// Whether an isolated executor route is selected. While it is, every desktop
/// verb is refused in this process.
///
/// Only macOS has the route (`macos_isolated` is a macOS module). Elsewhere the
/// server describes the request and performs no call, so there is nothing to
/// refuse.
fn routed() -> bool {
    #[cfg(target_os = "macos")]
    {
        // `selected()` rather than `active()`: when the backend was asked for
        // but the image is missing, the refusal is the answer, not a description.
        return super::macos_isolated::selected();
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// The refusal for a desktop verb the server would run in its own process.
///
/// The message begins with the stable code, so a client can match it, and it
/// names the verb and the way to run it instead.
fn route_through_daemon_required(tool: &str) -> anyhow::Error {
    let code = CODE_ROUTE_THROUGH_DAEMON_REQUIRED;
    anyhow::anyhow!(
        "{code}: `{tool}` would act on the desktop inside the MCP server process, which \
         holds no Agent Harbor grant or capability; desktop verbs run in the daemon, so run \
         the matching `ah desktop` verb instead"
    )
}

/// The MCP tool name of a request, for the refusal.
fn tool_name(request: &DesktopToolRequest) -> &'static str {
    match request {
        DesktopToolRequest::Shared(shared) => request_name(shared),
        DesktopToolRequest::Windows(_) => "desktop_windows",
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
/// The key comes from the request, and the request cannot carry a blank one —
/// `mcp_tools`' `remote_view_session` refuses it at the boundary. It is not
/// defaulted to the MCP server's own `--session` either; it is *checked*
/// against it (SEC-514). The server is the agent's: it was started for one desktop
/// session (`ah desktop mcp-server --session <id>`), and its verbs act on that
/// session only. Without the check an agent could start, stop or read the
/// remote view of any session in the registry — another agent's, or one on the
/// operator's own login session — which also defeated the exclusivity of an
/// agent's session (`Computer-Use.md` § "Session exclusivity"). Both keys go
/// through [`session_remote_view::resolve_session_key`], so a name and its id
/// are the same session, and a server with no session of its own acts on none.
fn execute_remote_view(
    request: &DesktopRequest,
    own_session: Option<&str>,
) -> Result<Option<serde_json::Value>> {
    use super::session_remote_view as verb;

    let bound = |requested: &str| -> Result<String> {
        let own = own_session.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
            anyhow!(
                "this desktop MCP server is bound to no desktop session, so it controls no \
                 remote view; the operator can use `ah desktop session remote-view` instead"
            )
        })?;
        let own_id = verb::resolve_session_key(Some(own))?;
        let requested_id = verb::resolve_session_key(Some(requested))?;
        if requested_id != own_id {
            bail!(
                "this desktop MCP server is bound to desktop session {own_id}; it does not \
                 control the remote view of session {requested_id}"
            );
        }
        Ok(own_id)
    };

    let value = match request {
        DesktopRequest::RemoteViewStart {
            session,
            provider,
            server_endpoint,
            access_token,
            web_client_url,
        } => {
            let session_id = bound(session)?;
            let provider = provider.clone().unwrap_or(RemoteViewProvider::Rustdesk);
            // wayvnc binds where `server_endpoint` says, and the noVNC web
            // client where `web_client_url` says: an agent must publish its
            // desktop on neither of every interface (SEC-514).
            if provider == RemoteViewProvider::Wayvnc {
                verb::require_loopback_bind(server_endpoint)?;
            }
            if let Some(web_client_url) = web_client_url {
                verb::require_loopback_bind(web_client_url)?;
            }
            let config = RemoteViewConfig {
                // The CLI flag's `default_value = "rustdesk"`, spelled once more
                // above because an MCP client omitting `provider` is the same
                // request as a CLI caller omitting `--provider`.
                provider,
                server_endpoint: server_endpoint.clone(),
                host_id: verb::host_id_for_session(&session_id),
                access_token: access_token.clone(),
                web_client_url: web_client_url.clone(),
            };
            verb::start_payload(&verb::start_surface(&session_id, &config)?)?
        }

        DesktopRequest::RemoteViewStop { session } => {
            let session_id = bound(session)?;
            verb::stop_payload(&session_id)?
        }

        DesktopRequest::RemoteViewStatus { session } => {
            let session_id = bound(session)?;
            verb::status_payload(&session_id, verb::surface_state(&session_id)?.as_ref())
        }

        _ => return Ok(None),
    };
    Ok(Some(value))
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
    use super::super::mcp_tools::WindowsToolRequest;
    use super::*;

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
        let result = execute_tool(&request, None).await.unwrap();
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
        let result = execute_tool(&request, None).await.unwrap();
        assert!(
            result.is_none(),
            "desktop_windows must stay describe-only without an isolated route, got {result:?}"
        );
    }

    /// The fail-closed refusal, on every platform.
    ///
    /// The macOS test above is the end-to-end one, but it is not compiled on
    /// Linux. This one exercises the decision itself: with a route selected a
    /// desktop verb the server would run is refused by name with the daemon
    /// code, and with no route it is let through to be described. It replaces
    /// the cross-platform `unimplemented_variants_still_fail_closed`, which
    /// tested the catch-all arm that the daemon-routing change removed.
    #[test]
    #[serial_test::parallel(env)]
    fn a_desktop_verb_is_refused_by_name_when_a_route_is_selected() {
        let scroll = DesktopToolRequest::Shared(DesktopRequest::Scroll {
            x: None,
            y: None,
            direction: "down".into(),
            amount: 3,
        });
        let windows = DesktopToolRequest::Windows(WindowsToolRequest {
            app: None,
            focused: false,
            workspace: None,
        });
        for (request, name) in [(&scroll, "desktop_scroll"), (&windows, "desktop_windows")] {
            let err = refuse_if_routed(tool_name(request), true)
                .expect_err("a desktop verb the server would run itself must be refused");
            let message = format!("{err:#}");
            assert!(
                message.starts_with(CODE_ROUTE_THROUGH_DAEMON_REQUIRED),
                "the refusal must begin with the daemon code, got {message}"
            );
            assert!(
                message.contains(name),
                "the refusal must name the verb it declined, got {message}"
            );
            refuse_if_routed(tool_name(request), false)
                .expect("with no route selected nothing is refused");
        }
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

    // -----------------------------------------------------------------
    // GA7 / D7: the server does not act on the desktop in its own process.
    //
    // With an isolated route selected, each desktop verb the server would run
    // itself is refused by name with the stable code. The daemon holds the
    // grant, and the `ah desktop` verbs reach it.
    // -----------------------------------------------------------------

    /// Selects the isolated route for one test. The test must be
    /// `serial(env)`: the variable is process-wide, and the snapshot puts the
    /// environment back when the test ends, even if it panics.
    #[cfg(target_os = "macos")]
    fn select_isolated_route() -> crate::test_env::EnvSnapshot {
        let snapshot = crate::test_env::EnvSnapshot::take();
        std::env::set_var("AH_DESKTOP_SESSION_BACKEND", "macos-isolated");
        snapshot
    }

    /// Under the isolated route, every desktop verb the server would run itself
    /// is refused by name, with the daemon code: the tree, the application and
    /// window listings, and input.
    ///
    /// Red before the change: with the route selected these verbs ran through
    /// `provider::*` in this process, so the call performed the OS operation
    /// (or failed with its error) and never answered with the daemon code.
    ///
    /// macOS only, because that is the only host with the route. It is run on
    /// the managed image (NEEDS-LIVE) and is not compiled on Linux.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::serial(env)]
    fn a_routed_desktop_verb_is_refused_in_process_with_the_daemon_code() {
        let _route = select_isolated_route();
        super::super::substrate::select_native_for_tests();
        let refused = [
            (
                DesktopToolRequest::Shared(DesktopRequest::GetTree {
                    app: None,
                    max_depth: None,
                }),
                "desktop_get_tree",
            ),
            (
                DesktopToolRequest::Shared(DesktopRequest::ListApps),
                "desktop_list_apps",
            ),
            (
                DesktopToolRequest::Shared(DesktopRequest::Key {
                    key: "Return".into(),
                }),
                "desktop_key",
            ),
            (
                DesktopToolRequest::Shared(DesktopRequest::Scroll {
                    x: None,
                    y: None,
                    direction: "down".into(),
                    amount: 3,
                }),
                "desktop_scroll",
            ),
            (
                DesktopToolRequest::Windows(WindowsToolRequest {
                    app: None,
                    focused: false,
                    workspace: None,
                }),
                "desktop_windows",
            ),
        ];
        for (request, name) in refused {
            let err = block_on(execute_tool(&request, None))
                .expect_err("a desktop verb the server would run itself must be refused");
            let message = format!("{err:#}");
            assert!(
                message.starts_with(CODE_ROUTE_THROUGH_DAEMON_REQUIRED),
                "the refusal must begin with the daemon code, got {message}"
            );
            assert!(
                message.contains(name),
                "the refusal must name the verb it declined, got {message}"
            );
        }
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
        let value = block_on(execute_tool(&request, Some("d-unrouted")))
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
            Some("d-parity"),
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
            Some("d-parity"),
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
            Some("d-parity"),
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
            Some("d-canonical"),
        ))
        .unwrap()
        .expect("the status verb must execute");
        assert_eq!(
            value,
            serde_json::json!({ "sessionId": "d-canonical", "state": "disconnected" }),
            "the nickname must be resolved to the canonical session id"
        );
    }

    /// SEC-514: the MCP server acts on the remote view of its OWN session only.
    ///
    /// At the base the request's session was resolved against the whole
    /// registry, so an agent's server could read, start or stop the remote view
    /// of any session — another agent's, or one on the operator's login
    /// session. Measured both ways: requests naming another session are
    /// refused and change nothing, and its own session's verbs still work
    /// (control). The server's session still never *substitutes* for the
    /// request's: an unknown session is refused, naming it.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn the_mcp_server_acts_only_on_its_own_sessions_remote_view() {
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
        register_desktop_session("d-other", None);

        // Another session has a live surface, started by its own owner.
        let other_surface = verb::start_surface(
            "d-other",
            &RemoteViewConfig {
                provider: RemoteViewProvider::Rustdesk,
                server_endpoint: "relay.example.com:21116".into(),
                host_id: verb::host_id_for_session("d-other"),
                access_token: Some("the-other-owners-password".into()),
                web_client_url: None,
            },
        )
        .expect("the other session's surface");
        let other_pid = *other_surface.pids.first().expect("a host PID");

        let status = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStatus {
                session: "d-other".into(),
            }),
            Some("d-server"),
        ));
        let stop = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStop {
                session: "d-other".into(),
            }),
            Some("d-server"),
        ));
        let unbound = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStatus {
                session: "d-server".into(),
            }),
            None,
        ));
        let unknown = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStop {
                session: "d-never-registered".into(),
            }),
            Some("d-server"),
        ));
        let own = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStatus {
                session: "d-server".into(),
            }),
            Some("d-server"),
        ));
        let other_still_up = verb::surface_state("d-other").unwrap().map(|e| e.pids);

        // Cleanup before asserting: the other host is deliberately running.
        assert!(verb::stop_surface("d-other").unwrap());
        assert!(child_exited(other_pid), "leaked host {other_pid}");

        let status = status.expect_err("status of another session's remote view was answered");
        assert!(
            format!("{status:#}").contains("bound to desktop session d-server"),
            "{status:#}"
        );
        stop.expect_err("another session's remote view was stopped through this server");
        assert_eq!(
            other_still_up,
            Some(vec![other_pid]),
            "the refused stop reached it"
        );
        unbound.expect_err("a server bound to no session acted on a remote view");
        let unknown = format!(
            "{:#}",
            unknown.expect_err("an unknown session was accepted")
        );
        assert!(unknown.contains("d-never-registered"), "{unknown}");
        assert_eq!(
            own.expect("control: the server's own session").expect("executes"),
            serde_json::json!({ "sessionId": "d-server", "state": "disconnected" })
        );
    }

    /// SEC-514: no `start` or `status` answer carries the access token — at the
    /// base `status_payload` serialized the whole entry, `config.accessToken`
    /// included, so anyone who could ask for the status read the password.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn remote_view_answers_never_carry_the_access_token() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, SessionsDirGuard, child_exited, write_fake_host,
        };
        use super::super::session_remote_view as verb;

        let _surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));
        register_desktop_session("d-token", None);
        const TOKEN: &str = "never-shown-7f3a9c";

        let started = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStart {
                session: "d-token".into(),
                provider: None,
                server_endpoint: "relay.example.com:21116".into(),
                access_token: Some(TOKEN.into()),
                web_client_url: None,
            }),
            Some("d-token"),
        ))
        .expect("start")
        .expect("executes");
        let status = block_on(execute_tool(
            &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStatus {
                session: "d-token".into(),
            }),
            Some("d-token"),
        ))
        .expect("status")
        .expect("executes");
        let cli_status =
            verb::status_payload("d-token", verb::surface_state("d-token").unwrap().as_ref());
        let pid = *verb::surface_state("d-token").unwrap().unwrap().pids.first().unwrap();
        assert!(verb::stop_surface("d-token").unwrap());
        assert!(child_exited(pid), "leaked host {pid}");

        for (what, value) in [
            ("start", &started),
            ("status", &status),
            ("CLI status", &cli_status),
        ] {
            assert!(
                !value.to_string().contains(TOKEN),
                "the {what} answer carries the access token: {value}"
            );
        }
        // Control: the answers are still the surface's (the provider is there).
        assert_eq!(status["provider"], serde_json::json!("rustdesk"));
    }

    /// SEC-514: an agent's wayvnc binds loopback only; `0.0.0.0` or a routable
    /// address would publish its desktop on the network.
    #[test]
    fn an_agents_remote_view_binds_loopback_only() {
        use super::super::session_remote_view::require_loopback_bind;
        for refused in [
            "0.0.0.0:5900",
            "192.168.1.5:5900",
            "[::]:5900",
            "example.com:5900",
        ] {
            assert!(
                require_loopback_bind(refused).is_err(),
                "{refused} was accepted"
            );
        }
        for accepted in [
            "127.0.0.1:5900",
            "[::1]:5900",
            "localhost:5900",
            "127.0.0.2:5901",
            "unix:/run/user/1000/ah/vnc.sock",
        ] {
            require_loopback_bind(accepted).unwrap_or_else(|e| panic!("{accepted}: {e:#}"));
        }
        assert!(
            require_loopback_bind("unix:").is_err(),
            "an empty socket path was accepted"
        );
    }

    /// SEC-514: the noVNC web client is checked like the VNC server: an agent
    /// asking for its browser viewer on every interface is refused before
    /// anything is launched, whatever the provider.
    // Unix only, like `register_desktop_session`, which it needs.
    #[cfg(unix)]
    #[test]
    fn an_agents_web_client_binds_loopback_only() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{RegistryDirGuard, SessionsDirGuard};
        use super::super::session_remote_view as verb;

        let _surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        register_desktop_session("d-web", None);
        for provider in [Some(RemoteViewProvider::Wayvnc), None] {
            let error = block_on(execute_tool(
                &DesktopToolRequest::Shared(DesktopRequest::RemoteViewStart {
                    session: "d-web".into(),
                    provider: provider.clone(),
                    server_endpoint: "127.0.0.1:5900".into(),
                    access_token: None,
                    web_client_url: Some("0.0.0.0:6080".into()),
                }),
                Some("d-web"),
            ))
            .expect_err("a web client on every interface must be refused");
            assert!(
                format!("{error:#}").contains("0.0.0.0:6080"),
                "the refusal names the endpoint: {error:#}"
            );
            assert!(
                verb::surface_state("d-web").unwrap().is_none(),
                "nothing may be started for a refused request ({provider:?})"
            );
        }
    }
}
