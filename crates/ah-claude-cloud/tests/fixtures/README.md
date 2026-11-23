# Cloud-session API fixtures

**Every file here is hand-made.** None is a capture of a real response. They
follow the shapes read from the Claude Code 2.1.322 binary and the fields seen
live on 2026-11-19, as recorded in
`specs/3rd-Party-Agents/Claude-Code-Web.md` (§ Verified programmatic surface,
§ Request shapes read from the 2.1.322 binary, § Fields the state mapping
reads). Ids, titles, repositories, branches and URLs are invented.

Scrubbed captures of real responses replace or join these once the read-only
account is valid again (spec § Test fixtures). A capture goes through
`scripts/scrub-cloud-fixture.py` (run it with `python3 -I`), which refuses to
write output that still holds a token or an e-mail address.

| File                                                                                           | Used by                     | Shape                                                                                                                                                                                                                                               |
| ---------------------------------------------------------------------------------------------- | --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sessions_page1.json`, `sessions_page2.json`                                                   | list walk                   | `{data, next_cursor, resume_token}`; `session_list02` is on both pages                                                                                                                                                                              |
| `session_states.json`                                                                          | `state_mapping_table`       | one case per row of the state table, with each unknown cause and the paused variants: `{name, rule, state, session, events?, unknown_cause?, pending_action?}`                                                                                      |
| `session_get_bare.json`, `session_get_session_wrapped.json`, `session_get_response_shape.json` | single-session read         | the bare, `{"session": …}` and `{"response_shape": …}` answers                                                                                                                                                                                      |
| `session_archived.json`                                                                        | `send_posts_one_user_event` | an archived session, refused before a post                                                                                                                                                                                                          |
| `events_page1.json` … `events_page3.json`                                                      | `events_cursor_roundtrip`   | ascending pages of `session_events01`, sequence 1 to 8 (page 2 repeats event 3, which the walk returns once): user, system, assistant text and `tool_use`, `tool_result`, `rate_limit_event`, `control_request` (`can_use_tool`), `env_manager_log` |
| `post_answer_201.json`, `post_answer_duplicate.json`, `post_error_403.json`                    | `send_posts_one_user_event` | `{"results": [{"sequence_num", "duplicate"?}]}` and the 403 of a device-bound session                                                                                                                                                               |
