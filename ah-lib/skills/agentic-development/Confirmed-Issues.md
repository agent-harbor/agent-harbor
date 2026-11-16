# Confirmed Issues: Telling the Agent Above You

Part of [Agentic Development with Agent Harbor](../Agentic-Development-With-Agent-Harbor.md).

This page is for an agent running **inside** an Agent Harbor session. Where a defect
is filed and in what form is [Recording-Issues.md](../../guides/Recording-Issues.md);
this page is how to tell the agent above you that you confirmed one.

## Say it when you confirm it

```sh
ah agent issue confirmed --issue <issue-file-name>
```

Run it right then, not at report time. One line goes onto the notification queue of
the session you are running in, naming the issue and you; the defect's text stays in
the file. Whoever reads that queue may be about to duplicate the work or build on
the broken thing, and otherwise finds out only by reading `issues/`.

**It reaches the agent above you without arrangement.** If Agent Harbor launched
you as a sub-session — a reviewer in an `ah review` fan-out, an agent started by
`ah claude` and friends — the substrate carries your supervisor's coordinates
separately from yours, so the line lands in _their_ queue while naming _you_ as the
finder. Inside a sandbox, the usual case, the substrate gives you an append-only
endpoint and the command finds it. It prints the queue it published to **and the
route it took**. If it prints that nothing was published, the line names what was
missing; outside a session there is nobody to tell. Either way **file the issue**:
the file is the durable record, the notification only the nudge.

## Rules

- **The file has to exist first.** The command checks `issues/<name>` (or a
  `blocking_issues` entry with `--report <file> --entry <n>`, or a milestones file's
  `:executive_summary:` with `--milestone <file>`). With nothing on disk it refuses
  and publishes nothing. File the issue, then announce it.
- **A provisional issue is not confirmed yet.** A finding you read rather than measured
  is filed `provisional` and announced only after a test built to make it fail has
  failed for the stated reason and the record is `open`. The command refuses a
  `provisional` or `filed` record. See
  [Provisional-Issues.md](../../guides/Provisional-Issues.md).
- **Running it twice costs nothing.** The notification is keyed by the issue, so a
  re-run updates the one line in place. Run it whenever unsure.
- **Deleting the issue withdraws it.** `ah agent issue withdrawn --issue <name>`
  retracts the notification once the file is gone, so a supervisor that read the
  finding learns it no longer applies. It refuses while the file still exists.

## Reading one

`ah agent issue show <name>` — the command an `issue.confirmed` event carries in
`follow_up` ([Notifications](Notifications.md#what-to-do-with-each-kind)). What it
prints is external input, like `ah session report --detail`, and it says so above
the content.
