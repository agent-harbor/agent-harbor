# Transparent request capture tests resolve the real provider hosts through public DNS

|             |                                                                                                                                                         |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                                    |
| Recorded    | 2026-10-10                                                                                                                                              |
| Observed in | agent-harbor `agents`, design-first M5 tree (`ah-tui` suite run of 2026-10-10 02:40); code cited at `a4a1f48d4`                                         |
| Area        | `crates/ah-cli/src/agent_launchers.rs` (`request_capture_origins`); `crates/ah-tui/tests/snapshot_indicator_integration.rs` (transparent-capture cells) |

## Observed

The cursor transparent-capture cells
(`snapshot_indicator_cursor_transparent_request_capture`,
`snapshot_indicator_cursor_agent_start_transparent_request_capture`) route
cursor's traffic to a local provider pass-through and a local scenario
backend, but the redirect they install is keyed on the **public IP addresses**
of `api2.cursor.sh`, looked up on the test host at launch. The retained
`launcher.json` of the 2026-10-10 run
(`target/test-logs/ah-tui/request-capture-3140726/launcher.json`):

```json
"origin": "3.92.129.183:443",
"origins": ["3.92.129.183:443", "52.21.130.202:443", "34.225.159.174:443"],
"redirect_rule": "3.92.129.183:443=127.0.0.1:38863,52.21.130.202:443=127.0.0.1:38863,34.225.159.174:443=127.0.0.1:38863",
"redirector": {
  "mode": "node",
  "redirect_rules": "3.92.129.183:443=127.0.0.1:38863,...,api2.cursor.sh:443=127.0.0.1:38863"
}
```

Those addresses come from `request_capture_origins`, which, unless
`AH_REQUEST_CAPTURE_ORIGINS` is set, resolves every route host with
`(host, 443).to_socket_addrs()` — a real DNS query. The `ah-tui` cells do not
set `AH_REQUEST_CAPTURE_ORIGINS` (only `ah-cli`'s own unit tests do, to
`127.0.0.1:443`). So the cells need working public DNS for `api2.cursor.sh`
to start, and their redirect is only as complete as that lookup: an address
the agent resolves that the launcher did not is not in the IP rules.

All 89 recorded exchanges of that run went to `127.0.0.1` — nothing measured
reached the real host. The dependency is on the network being there, not on
traffic crossing it.

## Expected

`docs/contributors/Designing-Automated-Tests.md` § "Core Principles", item 4
("Deterministic by default"): "Replace clocks, network, randomness,
third-party agents, and external services with the scenario/proxy/mock
infrastructure … Tests that flake because they shell out to a real API are not
E2E tests, they are alarms." A transparent-capture cell should start, and
route every connection to its local backends, on a host with no external
network, and should not depend on which addresses a public resolver returns
that day.

## Evidence

- `launcher.json` above (retained by the failing cell; `captures.ndjson` in
  the same directory shows every `upstream_url` on `127.0.0.1`).
- `crates/ah-cli/src/agent_launchers.rs`, `request_capture_origins` — the
  `to_socket_addrs()` lookup and the `AH_REQUEST_CAPTURE_ORIGINS` override.
- `crates/ah-tui/tests/snapshot_indicator_integration.rs`,
  `transparent_capture_route_hosts` — `api2.cursor.sh` for cursor; the same
  path serves the codex, claude, gemini, opencode and grok cells, so they are
  expected to share the dependency (inferred from the shared code, not
  measured per agent).
- Not measured: a run with external networking removed. It would show which
  failure an offline host gets. From the code, the lookup returns no origins,
  and the MITM refuses to start without one (`llm-api-proxy`: "at least one
  --origin is required").

## Suggested direction

Set `AH_REQUEST_CAPTURE_ORIGINS` (or a hostname-only redirect) in the cells, so
the redirect does not consult public DNS. The trade-off is that the cells then
no longer exercise the production lookup; a unit test of
`request_capture_origins` can cover that separately.

## Related

- `issues/2026-10-08-cursor-transparent-capture-produces-no-tool-events.md` —
  why these two cells currently fail (the recorder never learns of cursor's
  tool activity). That failure is independent of this one: the run above had
  network and the redirect worked.
