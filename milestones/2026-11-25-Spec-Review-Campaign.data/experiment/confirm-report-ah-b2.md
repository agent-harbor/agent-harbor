<!-- cspell:disable -->

# Report: spec-review batch ah-b2 (agent-harbor), 2026-11-29

All ten documents in `file_first` are in `agent-harbor` (GitHub visibility INTERNAL, viewer ADMIN). Its tracker is its own `issues/`, landed on `agents` (precedent IR-01/IR-02). I worked from a fresh full-history clone (`--filter=blob:none`, not shallow) at `agents` @ `0204ff72ac`. Every record and spec change is in that private repository, and no public repository was touched.

## Counts

|                                                        |                                                                                                               |
| ------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------- |
| Findings checked                                       | 10                                                                                                            |
| Held                                                   | 3 (#3, #4, #9)                                                                                                |
| Held in part                                           | 4 (#1, #2, #6, #7)                                                                                            |
| Rejected                                               | 3 (#0, #5, #8)                                                                                                |
| Duplicates                                             | 0                                                                                                             |
| Filed as provisional                                   | 0 (the bound was already full; see below)                                                                     |
| Filed and landed `open` (demonstrated by a comparison) | 2 (#9, #2's Glossary part)                                                                                    |
| Specs changed                                          | 2 commits (3 files)                                                                                           |
| Gap filed                                              | 1 issue (the #9 record, restated as the code's divergence). #2 needs no gap because the code already matches. |
| Milestones plans filed                                 | 0                                                                                                             |
| Waiting in the ledger                                  | 6 (#3, #4, #6, #1, #7, and #2's remaining decision question)                                                  |
| Precision                                              | held / checked = 3/10 = **0.30**; held or held in part / checked = 7/10 = 0.70                                |

**Bound.** At the start, `agents` already held 10 unconfirmed records: 9 `provisional` and 1 `provisional (awaiting decision)`, six of them from batch ah-b1. So no new provisional record could be filed. Only findings demonstrated by a comparison were landed, directly `open`. Every other finding that held is in `ledger-waiting.json`, with the checker's corrections to apply before filing.

## Verdicts (full detail in `checks.json`)

| #   | Finding                                              | Verdict                                                                                                                                                                                                                                                                                            | Kind / severity (checker's) |
| --- | ---------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------- |
| 0   | No isolation contract for untrusted tenants          | **does not hold.** `Remote-LLM-Proxy.md` § Non-goals: "Hosted multi-tenant proxying is out of scope." § The portable policy: the policy "can therefore only fail to narrow, never widen". The finder concedes the scenario is the excluded deployment.                                             | design / low, below the bar |
| 1   | Hosted data-access authorization missing             | holds in part. Hosted auth is specified as (org, user, team) with live membership. What is missing is a hosted _delegated session_ capability: a non-local credential becomes a `RestCredential` principal without the session's grants. It reaches only session-history and account-limits today. | gap / medium                |
| 2   | Terminality contradicts continuation                 | holds in part. ASS §2.1 already scopes terminality to the execution for stopped/interrupted. What stands: the Glossary contradicts §2.1 and omits `interrupted`; whether a delivery may continue a completed/failed/cancelled session is an open question for the owner.                           | contradiction / medium      |
| 3   | Rollover can pick an incompatible account            | holds. Remote alternates are every account of the agent, while local mode filters them (`proxy_alternate_is_compatible`).                                                                                                                                                                          | gap / high                  |
| 4   | Source restrictions do not follow derived data       | holds. The governing set lives only on the reading session's row, and a transcript read via `session-history` carries none of its sources' restrictions.                                                                                                                                           | gap / high                  |
| 5   | `Resuming` has no failure/recovery protocol          | **does not hold.** `Task-Resource-Management.md` §8 (epoch fence, STONITH, fenced snapshot), Session-Lifecycle § Resume (refuse, stay Dormant), and resume-attempt generation markers in `session_delivery.rs` already cover it.                                                                   | gap / low, below the bar    |
| 6   | Per-request rollover breaks multi-request operations | holds in part. Cursor's `RunSSE`+`BidiAppend` can be split across accounts by another connection's switch. The RFC 9110 argument is overstated because only fully read 401/403/429 are replayed, and Amp's path is unverified.                                                                     | gap / medium                |
| 7   | Disclosure controls stop at the browser              | holds in part. Inside `Restricted-Sessions-and-Credential-Isolation.md`, the promise "nor exfiltrate observed data over an unsanctioned channel" has a mechanism only for the browser domain. The SDS part is a stated scope. The spec is a Draft and M3 is planned.                               | gap / low                   |
| 8   | Ambiguous transport result duplicates input          | **does not hold.** The PTY fallback happens only on `Unavailable`; an ambiguous result is quarantined as `uncertain`; expired in-flight claims move to `uncertain`, never back to pending; API.md has `delivery_uncertain`.                                                                        | gap / low, below the bar    |
| 9   | Proxy refresh still leaves the Google request failed | holds. Q21's reason ("whose own recovery retries the request") contradicts the same spec's observation that agy and Gemini CLI do not retry.                                                                                                                                                       | contradiction / medium      |

The checkers were two fresh sub-agents, each in its own worktree. Each saw only the claims and the repository; neither saw the answers or the other's work. The three sensitive-data findings had empty `fields`, so each checker got that finding's own paragraph and nothing else (friction note).

## Commits (all on `agent-harbor` `agents`, pushed 0204ff72a..79a928ab0, `repro check: OK`, no `--no-verify`)

| Commit      | What                                                                                                                                                                                                                                                                                             |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `fd62feafa` | Record filed `open`: `issues/2026-11-29-a-google-login-401-the-proxy-refreshes-is-passed-on-to-agy-and-gemini-cli-which-never-retry-it.org`. The comparison command and its output are in `* Evidence`.                                                                                          |
| `4f2e8b139` | Record filed `open`: `issues/2026-11-29-the-glossary-says-a-terminal-status-ends-the-session-and-omits-interrupted-while-stopped-and-interrupted-are-resumable.org`. The comparison of the Glossary entry with `is_terminal`, `TERMINAL_STATUSES`, ASS §2.1 and SAS decision 5 is in the record. |
| `a64344747` | Spec: `specs/Glossary.md` _Terminal Status_ now scopes terminality to the current execution, says which statuses end the work and which only the execution, and lists `interrupted`. The same commit deletes the Glossary record, closed as fixed; the code already agreed.                      |
| `00dd98f8e` | Spec: `specs/Remote-LLM-Proxy-Google-Logins.md` (one replay after a refresh that a 401 triggered, under the switch-replay conditions; ☐ status marker; Verification line) and `specs/Remote-LLM-Proxy-Account-Selection.md` (both statements of the 401 rule). Held logins keep Q21.             |
| `79a928ab0` | Gap: the Google record restated as `divergence`, `open (spec revised 00dd98f8e; the code still passes the 401 on)`, with the test change that demonstrates it.                                                                                                                                   |

`ah lint` passed on both records. The spec texts carry no status field, so nothing was marked Approved. The only marker added is ☐ for the unbuilt replay.

## What only a live run or an operator decision can settle

- **Google 401 replay (record open).** Change `agy_google_login_is_served_and_refreshed_on_the_proxy_host` (and the Gemini CLI test) to expect that the same request is answered 200 after the forced 401. That needs a build of `llm-api-proxy`'s tests; I built nothing. Q21 is an agent-recorded design decision. I narrowed it for Google logins rather than overturning it, and the owner may prefer otherwise.
- **#2 remainder (decision).** May a message delivered to a `completed`/`failed`/`cancelled` session continue it? Session-Lifecycle § Session State and the delivery test table say yes; SAS decision 5 (operator) and ASS §2.1 say no. This is in the ledger as an awaiting-decision record to file when the bound frees. I took the `session_delivery.rs` test-table detail from the checker and did not re-read it.
- **#3, #4, #6, #1, #7.** Each needs an adversarial test (remote alternate filtering; a session-history read across accounts; a Cursor switch mid-run; a hosted SDK token reaching session-history search; agent-domain egress of dropbox artifacts). They are held in `ledger-waiting.json` until places free.

## Proposed amendments (below the bar, not made)

- `Session-Lifecycle.md` § Session State: draw the `Resuming → Dormant` failure edge and link `Task-Resource-Management.md` §8 and the resume-attempt markers (from #5).
- `Session-Lifecycle.md` § Unified Delivery: say that the terminal transport is tried only when no structured consumer is registered, not after any consumer error (from #8).
- `Remote-LLM-Proxy.md` § Non-goals already excludes multi-tenant proxying. At most, add an operator note that one proxy instance serves one trust domain (from #0).

## Files in this directory

`checks.json` (all 10 verdicts with quotes), `ledger-waiting.json` (6), `friction-notes-ah-b2.md` (9 notes), `progress.log`. The working clones under `work/` (`ah`, `reprobuild-llm-agent-packages`) are kept. The checker worktrees are removed.

STAGE F DONE
