# New questions (re053 reconciliation)

These are operator questions that confirmation batches d080, d082 and d084 raised in their own `questions-d08x.md` files. None of them is in `questions/index.tsv`, so they are listed here. Those batch files are not in this directory. Each entry quotes the batch report, and its options come from that report or from the batch's `checks.json`. Where the report drafted a recommendation, it is quoted.

## new:1. Jules `--parallel` attempts (d080 F24)

`ah task cloud submit --agent jules-cloud --parallel N` starts N Jules attempts but returns one session id, so the attempts have no lifecycle that Agent Harbor can represent. Should Agent Harbor model the attempts as a group, withdraw `--parallel`, or document it as fire-and-forget?

- Options: (a) model the attempts as a group (the returned id is a group, the other attempt ids can be listed, and status/results are defined for mixed outcomes); (b) withdraw `--parallel`; (c) document it as fire-and-forget.
- Finding: `cov-agent-harbor-docs-s1` / "parallel attempts have no representable lifecycle".
- Report (reports/d080/report.md): "**Q1 (F24):** `ah task cloud submit --agent jules-cloud --parallel N` starts N Jules attempts but returns one session id. Should Agent Harbor model the attempts as a group, withdraw `--parallel`, or document it as fire-and-forget? Recommended: withdraw it now, and design the group when someone needs it. The file has the drafted wording."

## new:2. Two different voice triggers in one utterance (d082 F4)

When one utterance contains two different triggers (for example "Vega, start the classroom game"), the spec has no rule for which app starts. Nested triggers cover a second trigger during a running session, not two in one utterance.

- Options: (a) one utterance starts one session, and the earliest verified onset wins (recommended); (b) another precedence rule chosen by the operator.
- Finding: `cov-agent-harbor-specs-s2` / "high simultaneous different voice triggers have no arbitration contract". Ledger L-F4 (awaiting decision).
- Report (reports/d082b/report.md): "**Q1 (F4):** when one utterance holds two different triggers ("Vega, start the classroom game"), which app starts? Recommended: one utterance, one session, the earliest verified onset wins."

## new:3. Resume summary after a checkpoint upgrade (d082 F20)

After a checkpoint upgrade, a scheduled wakeup or watcher that an idle agent held is lost until someone prompts it. Delivering the resume summary at once would break the approved OD-17 rule ("an upgrade at an idle prompt never starts a turn by itself"). May a checkpoint upgrade start a turn to restore a schedule or watcher that the agent will not re-arm by itself?

- Options: (a) yes, send the summary at once, but only in that case (recommended); (b) no, keep OD-17 as written and accept the loss.
- Finding: `cov-agent-harbor-specs-s3` / "live upgrades md the resume summary safe checkpoint lu areq8". Ledger L-F20 (awaiting decision).
- Report: "**Q2 (F20):** may a checkpoint upgrade start a turn to restore a schedule or watcher the agent will not re-arm itself? Recommended: yes, send the summary at once in that case only." Disposition: "delivering the summary at once breaks the approved "an upgrade at an idle prompt never starts a turn by itself" (OD-17)."

## new:4. Session that hangs before its first request (d084 Q1, finding 19)

Proxy silence detection classifies a stalled stream, but a session that never sends its first request is never noticed or recorded. Should proxy silence detection classify such a session?

- Options: (a) yes, specify a startup-silence classification; (b) no, leave startup hangs outside proxy silence detection.
- Finding: `agent-supervision-anti-halting` / "startup silence and a partially delivered stalled response have no specified classification". The stalled-stream half is settled by spec a9dd4fbb51 (on agents). Only the startup half is open. It waits in reports/d084b/ledger-waiting.json (index 19).
- Report (reports/d084b/report.md): "Q1: Should proxy silence detection classify a session that never sends its first request (finding 19)?" Check reason: "Table covers neither no-request-yet nor partially streamed stall; code settles the stall case; startup hang never noticed and unrecorded."

## new:5. Evidence that an intervention prevented a halt (d084 Q2, finding 20)

A stall incident closes on any command that exits 0 after the conclusion, or on any file write, and the metric then counts it as "resumed forward progress" without showing that the blocked work moved. What evidence should confirm that an intervention prevented a halt?

- Options: (a) keep the current rule (any successful activity after the conclusion); (b) require evidence that the blocked work itself moved forward.
- Finding: `agent-supervision-anti-halting` / "successful unrelated activity can be counted as recovery of an unresolved stall". It waits in the d084b ledger (index 20).
- Report: "Q2: What evidence confirms that an intervention prevented a halt (finding 20)?"

## new:6. Completed, unlanded branch in the AREQ ledger (d084 Q3, finding 22)

An approved AREQ card that exists only on a branch whose plans are all completed, but not merged, drops out of the undelivered inventory before it is merged into `agents`. This contradicts FM-AREQ44. Does such a branch stay in the AREQ ledger's scan set (FM-AREQ43 vs FM-AREQ44)?

- Options: (a) FM-AREQ44 governs, and the branch stays scanned until it is merged; (b) FM-AREQ43 governs, and FM-AREQ44 is narrowed.
- Finding: `agent-supervision-anti-halting` / "completing work can remove an unshipped requirement from the ledger's scan set". It waits in the d084b ledger (index 22).
- Report: "Q3: Does a completed, unlanded branch stay in the AREQ ledger's scan set (FM-AREQ43 vs FM-AREQ44, finding 22)?"

## new:7. AREQ id allocation and colliding cards (d084 Q4, finding 21)

AREQ identity is the id plus the repository, ids are allocated per branch, and only merge-time renumbering resolves collisions. Two different cards with one id are silently merged by the ledger. Should AREQ numbers be allocated across the workspace, and what should the ledger do with two different cards that share an id?

- Options: (a) workspace-wide allocation, as the code already narrows to, written into FM-AREQ41; (b) keep per-branch allocation, and make the ledger refuse or report duplicates instead of merging them.
- Finding: `agent-supervision-anti-halting` / "areq identity collides before the merge time renumbering rule can help". It waits in the d084b ledger (index 21). The text is FM-AREQ41, which is authoritative.
- Report: "Q4: Should AREQ numbers be allocated across the workspace, and what does the ledger do with two different cards that share an id (FM-AREQ41, finding 21)?"

## new:8. How a capped full listing reaches the tail (d084 Q5, finding 24)

Provider caps (GROK_PAGE_CAP, CHATGPT_OFFSET_CAP) stop a full listing, and every run restarts from the front. Unchanged conversations past the cap are therefore never copied. How does a capped full listing reach the tail?

- Options: (a) keep the recorded §6.6 choice (restart from the front, so the tail stays unreachable); (b) persist a continuation and scan generation, as the finding proposes, which overturns §6.6.
- Finding: `chat-history-encrypted-store` / "a large account can never finish its first full listing". It waits in the d084b ledger (index 24): "overturns the recorded §6.6 choice, operator decision Q5".
- Report: "Q5: How does a capped full listing reach the tail (finding 24)?"

## new:9. Chat-history AAD and `session_kind` (d084 Q6, finding 26)

§2.1 of the threat model claims that the AAD defends against tampering with `session_kind`. The §3.1 AAD and the code do not bind `session_kind`, and filters read the plaintext column before decryption. Should the AAD bind `session_kind`, or should §2.1 stop making that claim?

- Options: (a) bind `session_kind` (a versioned routing header) in the AAD; (b) remove the claim from §2.1.
- Finding: `chat-history-encrypted-store` / "...coding classification without moving or modifying the sealed payload...". Record: agent-harbor `issues/2026-11-30-the-chat-history-threat-model-says-the-aad-defends-session-kind-tampering-but-the-aad-does-not-bind-session-kind.org`, `open (awaiting decision)`, filed in 2258b98b7c.
- Report: "Q6: Should the chat-history AAD bind `session_kind`, or should §2.1 stop claiming it (finding 26)?"
