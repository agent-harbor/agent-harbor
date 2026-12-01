# Cloud-session API fixtures

Two kinds of file live here (spec `specs/3rd-Party-Agents/Claude-Code-Web.md`
§ Test fixtures):

- **Real scrubbed captures**, the `real_*.json` files. They are answers to
  read-only `GET`s against a live account on 2026-11-23, put through
  `scripts/scrub-cloud-fixture.py` (run with `python3 -I`). Every id, title,
  repository, branch, URL, path, opaque cursor and free text is a stable
  placeholder (the same placeholder stands for the same original string across
  all of them, since they were scrubbed in one run); event sequence numbers and
  the events pages' numeric `next_cursor`s are real. The scrubber refuses output that
  still holds a token, a JWT or an e-mail address.
- **Hand-made fixtures**, every other file. None is a capture. They follow the
  shapes read from the Claude Code 2.1.322 binary and the fields seen live, and
  they stay for what the live account did not show: `waiting-approval` and
  `waiting-github` (no `can_use_tool` request was pending), `failed`,
  `archived`, a `rejected` rate limit, unlisted values, numeric
  `sequence_num`s (the lenient reader takes a number as well as the live
  digit string), and the `POST`
  answers (the account may not be written to). Their ids, titles,
  repositories, branches and URLs are invented.

## Real captures

| File                                                                                 | Used by                                                                                                     | What it is                                                                                                                                                                                           |
| ------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `real_list_page1.json` … `real_list_page3.json`                                      | `real_fixtures_pagination`, `real_fixtures_state_mapping`                                                   | three list pages of six sessions each, chained by their real `next_cursor` (page 3 has none); all idle and active, 16 `blocked` and 2 `completed`, each with an object `current_branches`            |
| `real_session_get1.json` … `real_session_get3.json`                                  | `real_fixtures_pagination`, `real_fixtures_state_mapping`, `real_events_control_requests_are_not_approvals` | single reads in the `{"response_shape": …}` wrapper, with `client_presence`, `metadata`, `post_turn_summary`, `requires_action_details_list`, `security_tier` and `session_url`; get 3 has no branch |
| `real_events_s1_asc_page1.json` … `real_events_s1_asc_page4.json`, the same for `s2` | `real_fixtures_pagination`, `real_events_control_requests_are_not_approvals`                                | two sessions' first 60 events, ascending, 15 per page, chained by their real cursors; `s2` holds the `initialize`, `set_permission_mode` and `register_repo_root` requests and their answers         |
| `real_events_s1_desc_page1.json`, `real_events_s2_desc_page1.json`                   | `real_fixtures_pagination` (`s1`)                                                                           | the newest ten events of each session, descending                                                                                                                                                    |
| `real_error_400_invalid_session_id.json`                                             | `real_fixtures_pagination`                                                                                  | the 400 `invalid_request_error` a malformed session id answers                                                                                                                                       |

Hand edits after scrubbing, and why:

- **`next_cursor` removed from `real_events_s1_asc_page4.json` and
  `real_events_s2_asc_page4.json`.** The capture stopped after four pages, so
  page 4 still named a next page that was never read. Without the edit the
  walk would ask the fixture server for a page it does not have.
- **`status_category` and `rateLimitType` values restored.** The captures were
  scrubbed before the scrubber kept these keys, so their identifier values had
  become placeholders. Each placeholder was put back to the one value it
  stands for: `need_input` (on exactly the `blocked` sessions) and `completed`
  for `status_category`; `five_hour`, `seven_day` and
  `seven_day_overage_included` for `rateLimitType`, matched by the
  `utilization` and `resetsAt` of the `unifiedWindows` entry of that name
  (`seven_day_overage_included` is the one left). `overageStatus` and
  `overageDisabledReason` stay placeholders: their values were not recorded.
- **`toolu_…` keys replaced.** The scrubber kept keys verbatim then, and a few
  maps are keyed by real tool-use ids; those keys became `toolu_scrubbed_keyN`.
  The scrubber now replaces id-shaped keys itself, with the placeholder the
  same id gets as a value.
- **Real `sequence_num` and `next_cursor` values restored (2026-11-23).** The
  scrubber had replaced them like any string (`scrubbed-N`). They were put back
  from a second read-only pass the same day over the same two sessions, each
  page matched to its capture by its exact sequence of payload `type`s. The
  scrubber now keeps digit-only values of these two keys.

What the captures show that the hand-made set did not:

- `sequence_num` is a **digit string** on the wire (`"16"`, not `16`), and
  each session's events are numbered contiguously from `"1"`: the ascending
  pages hold 1–15, 16–30, 31–45 and 46–60.
- An events page's `next_cursor` is its last event's `sequence_num`
  (`"15"`, `"30"`, `"45"`; on the descending pages `"656"` after 665…656 in
  `s1` and `"16099"` after 16108…16099 in `s2`).
- An events page also carries a `resume_cursor`. It was scrubbed, but its
  placeholder is the one its page's `next_cursor` had, so it held the same
  value on every page whose `next_cursor` was recorded.

## Hand-made fixtures

| File                                                                                                       | Used by                                                       | Shape                                                                                                                                                                                                                                                                                                       |
| ---------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sessions_page1.json`, `sessions_page2.json`                                                               | list walk                                                     | `{data, next_cursor, resume_token}`; `session_list02` is on both pages                                                                                                                                                                                                                                      |
| `session_states.json`                                                                                      | `state_mapping_table`                                         | one case per row of the state table, with each unknown cause, the paused variants, the idle `blocked` sessions with and without a branch, and approval versus non-approval `control_request`s: `{name, rule, state, session, events?, unknown_cause?, pending_action?, state_detail?}`                      |
| `session_get_bare.json`, `session_get_session_wrapped.json`, `session_get_response_shape.json`             | single-session read                                           | the bare, `{"session": …}` and `{"response_shape": …}` answers                                                                                                                                                                                                                                              |
| `session_archived.json`                                                                                    | `send_posts_one_user_event`                                   | an archived session, refused before a post                                                                                                                                                                                                                                                                  |
| `events_page1.json` … `events_page3.json`                                                                  | `events_cursor_roundtrip`                                     | ascending pages of `session_events01`, sequence 1 to 8 (page 2 repeats event 3, which the walk returns once): user, system, assistant text and `tool_use`, `tool_result`, `rate_limit_event`, `control_request` (`can_use_tool`), `env_manager_log`                                                         |
| `post_answer_201.json`, `post_answer_duplicate.json`, `post_error_403.json`                                | `send_posts_one_user_event`                                   | `{"results": [{"sequence_num", "duplicate"?}]}` and the 403 of a device-bound session                                                                                                                                                                                                                       |
| `github_auth_connected.json`, `github_auth_not_connected.json`                                             | `preflight_catches_missing_github_connection`, `cloud_launch` | the answer of `GET /api/oauth/organizations/<org>/sync/github/auth`, `{is_authenticated, auth_source?}`, as the 2.1.322 binary's `checkGithubTokenSynced` reads it (CLD-M3; no live answer was captured)                                                                                                    |
| `repo_access_installed.json`, `repo_access_undetermined.json`, `repo_access_401_github_not_connected.json` | the preflight's `repo-access` tests                           | the answers of `GET /api/oauth/organizations/<org>/code/repos/<owner>/<name>` that the binary's `checkGithubAppInstalled` distinguishes: `status.app_installed` true, `status` null (undetermined), and the 401 whose `error.details` is `{error_code: auth_required, type: github}` (GitHub not connected) |
