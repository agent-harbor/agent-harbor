# Spec vs implementation audit: `specs/3rd-Party-Agents/` P–Z (area 3p-c)

<!-- cspell:words prds -->

Session `high-mem-server:audit-ah-3p-c@cloud-mgr`, managed by audit-mgr.
Read at `origin/agents` `0abed1535a29`. Before filing, every cited spec and
code file was re-checked and found unchanged at `70a2eb2caeb7`. The audit read the code and did not
run it: no builds and no tests. Cross-session claims are in
`~/audit-mgr/bin/audit-claim` (area `3p-c`).

Classifications: OK, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS.

Issues filed: 21 (1 security: Z1, reported to the operator).

## Sections

| Spec                                                        | Status | Checkable claims | OK  | Issues filed |
| ----------------------------------------------------------- | ------ | ---------------- | --- | ------------ |
| Prompt-Caching.md                                           | done   | 38               | 34  | 1            |
| Qwen-Code.md, Qwen-Recording-Notes.md                       | done   | 35               | 27  | 3            |
| README.md                                                   | done   | 14               | 4   | 1            |
| Session-Forking-Implementation-Details.md                   | done   | 51               | 27  | 8            |
| Sourcegraph-Cody-CLI.md                                     | done   | 9                | 9   | 0            |
| VS-Code-Extension-Automation.md, VS-Code-Extensions-Note.md | done   | 27               | 16  | 3            |
| Zai-ZCode.md                                                | done   | ~78              | 51  | 5            |

## Findings

### VS-Code-Extensions-Note.md / VS-Code-Extension-Automation.md

The Automation file is a research survey of upstream VS Code mechanisms and
places no requirement on Agent Harbor. Its one concrete AH reference (the
mock server, `tests/tools/mock-agent/start_test_server.py --port`, default 18080) is OK. The Agent Harbor VS Code Bridge does not exist, as expected
for work the note labels future.

| #   | Class       | Finding                                                                                                                                                                                                    | Issue                                                                                                                  |
| --- | ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| V1  | CONTRADICTS | Windsurf, Crush and Groq are among the "12 CLI agents already integrated", against the template's supported set. Includes "Codex (custom flake)" and Groq being absent from the dev shell.                 | `issues/2026-12-10-the-vs-code-extensions-note-counts-windsurf-crush-and-groq-among-twelve-integrated-cli-agents.org`  |
| V2  | CONTRADICTS | "Cline: no standalone CLI; not feasible", yet AH has a verified Cline CLI hook contract (`install_cline_hook` is called only from tests); the note also contradicts itself on Cline                        | `issues/2026-12-10-the-vs-code-extensions-note-says-cline-has-no-cli-while-agent-harbor-installs-a-cline-cli-hook.org` |
| V3  | CONTRADICTS | "Use cursor-cli / Copilot CLI, not the extension" ignores `ah cursor-gui` and the Copilot Chat session reader                                                                                              | `issues/2026-12-10-the-vs-code-extensions-note-ignores-the-cursor-gui-launcher-and-copilot-chat-session-reader.org`    |
| V4  | UNSPECIFIED | The note's status tables omit AH's read-only ingestion of IDE agent sessions (Windsurf Cascade, Copilot Chat, Cursor). It is documented elsewhere (`specs/CLI/session.md`, `Native-Session-Migration.md`). | not filed (covered by V3's fix)                                                                                        |

### README.md (multimodal media draft)

| #   | Class          | Finding                                                                                                                                                                             | Issue                                                                                                                                                                        |
| --- | -------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| R1  | CONTRADICTS    | Three media staging paths: `/tmp/ah-media/<session>/`, `/workspace/.ah-media/…`, and the milestone's `/workspace/.ah-media/<uuid>`                                                  | `issues/2026-12-10-the-third-party-agents-media-draft-names-two-staging-paths-and-the-milestone-a-third.org`                                                                 |
| R2  | MISSING        | ACP `session/prompt` accepts only a string, and `initialize` advertises image/audio false                                                                                           | already recorded: `issues/2026-11-12-the-daemons-acp-socket-closes-every-connection-without-a-remote-server.org`; `milestones/ACP.server.status.md` (unchecked deliverables) |
| R3  | MISSING        | No media staging, translation, cleanup or `harborMediaId`                                                                                                                           | planned: `milestones/ACP.server.status.md`. The cleanup step (README § 2 item 4) has no deliverable there.                                                                   |
| R4  | MISSING        | The promised per-agent media sections and REST/ACP attachment endpoints in `specs/REST-Service/API.md` / `ACP.extensions.md` are not written                                        | covered by the same milestone deliverables; not filed                                                                                                                        |
| R5  | (not a defect) | `resources/acp-specs/docs` is absent from a fresh clone; it is populated by `just sync-vendor-deps` (`.repo-manifest.xml`)                                                          | not filed                                                                                                                                                                    |
| R6  | UNSPECIFIED    | AH's ACP server hard-codes `promptCapabilities {image,audio,embeddedContext: false}` (`crates/ah-rest-server/src/acp/translator.rs`, `crates/ah-cli/src/acp.rs`); no spec states it | not filed                                                                                                                                                                    |

### Sourcegraph-Cody-CLI.md

All 9 checkable claims are OK. AH has no Cody adapter, packaging or
credential code, which is consistent with the deprecation the spec
records. The rest of the spec is upstream facts.

### Session-Forking-Implementation-Details.md

| #   | Class                 | Finding                                                                                                                                                                                | Issue                                                                                                                                              |
| --- | --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| S1  | DIFFERS               | A branch from any snapshot is seeded with the parent's whole history (`handlers/sessions.rs` passes `timeline.len()`)                                                                  | already recorded: `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org` (planned)                                                      |
| S2  | MISSING               | Fork points are never validated                                                                                                                                                        | planned: `AFG-M5` in `milestones/2026-11-30-Fault-Injection-and-Forking-Gaps.milestones.org`                                                       |
| S3  | MISSING               | Writers never refuse a fork they cannot reproduce                                                                                                                                      | planned: `AFG-M4`, same file                                                                                                                       |
| S4  | DIFFERS               | `FilteredSnapshotPolicy` skips unmatched / no-timeline events, no rate limit                                                                                                           | `issues/2026-12-10-filtered-snapshot-policy-skips-the-events-the-forking-spec-says-it-snapshots.org`                                               |
| S5  | DIFFERS               | Claude writer drops thinking (declared `WriterLoss::Thinking`)                                                                                                                         | `issues/2026-12-10-the-claude-session-writer-drops-thinking-blocks-the-forking-spec-says-it-writes.org`                                            |
| S6  | DIFFERS               | Claude `inject_message` on an empty prefix: random session id, cwd `.`                                                                                                                 | `issues/2026-12-10-claude-inject-message-on-an-empty-prefix-names-a-random-session-and-cwd-dot.org`                                                |
| S7  | CONTRADICTS           | Injected messages appended as user turns vs Agent-Time-Travel's `pending_turn`                                                                                                         | `issues/2026-12-10-the-forking-spec-appends-every-injected-message-as-a-user-turn-time-travel-makes-the-last-the-prompt.org`                       |
| S8  | CONTRADICTS           | "Never moves a fork request" vs Agent-Time-Travel "snap to nearest prior snapshot"                                                                                                     | `issues/2026-12-10-the-forking-spec-never-moves-a-fork-request-time-travel-snaps-it-to-the-prior-snapshot.org`                                     |
| S9  | DIFFERS + CONTRADICTS | `REC_SNAPSHOT` layout: code, this spec and `ah-agent-record.md` give three layouts                                                                                                     | `issues/2026-12-10-three-documents-give-three-rec-snapshot-layouts.org`                                                                            |
| S10 | DIFFERS               | AntiGravity snapshot fork written under the parent's conversation id, with `fs::write`                                                                                                 | `issues/2026-12-10-an-antigravity-snapshot-fork-is-written-under-the-parents-conversation-id.org`                                                  |
| S11 | DIFFERS               | Stale agent notes: Goose "JSONL" (is `sessions.db`), Claude path encoding                                                                                                              | `issues/2026-12-10-the-forking-specs-goose-and-claude-agent-notes-are-stale.org` (3p-b claimed the same Goose claim in `Goose-Recording-Notes.md`) |
| S12 | DIFFERS               | Bash is always "may modify" (`expected_events.rs`), not analysed by `analyze_command_for_mutations`; spec's `ExpectedEventSource`/`ExpectedEventKind`/`ArgMatcher` types do not exist  | not filed: the conservative default is a safe superset and the spec block is illustrative                                                          |
| S13 | MISSING               | Illustrative components absent: `LlmProxyEventCollector`, `ScenarioEventCollector`, `SessionVerifier`, `SessionForkingTestHarness`, hook-triggered snapshots, session-end verification | not filed: spec words them as optional sketches                                                                                                    |

### Prompt-Caching.md

| #   | Class       | Finding                                                                                                                                   | Issue                                                                                                                                                    |
| --- | ----------- | ----------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| P1  | DIFFERS     | `upstream_account_fingerprint` does not group Anthropic keys by workspace / Vertex by project; durable affinity record has no fingerprint | `issues/2026-12-10-the-cache-boundary-fingerprint-does-not-group-anthropic-keys-by-workspace-or-vertex-by-project.org`                                   |
| P2  | DIFFERS     | Spec names dev-shell Claude 2.1.300; it is 2.1.322 (and the 2.1.272 matrix rows are below the 2.1.280 floor)                              | not filed: the spec already says the rows need re-measuring; EP15 (`milestones/2026-10-06-Enabled-Practices.milestones.org`) keeps it current            |
| P3  | CONTRADICTS | Anchors into Credentials-Management that GitHub does not generate                                                                         | already recorded: `issues/2026-11-26-twelve-spec-links-into-credentials-management-and-the-editor-prds-use-heading-anchors-github-does-not-generate.org` |
| P4  | UNSPECIFIED | Fork mechanisms have no production caller besides the Manager ACP host; process fork does not pin the model                               | planned: EP11                                                                                                                                            |

### Qwen-Code.md / Qwen-Recording-Notes.md

| #   | Class       | Finding                                                                                                                                                                                                                 | Issue                                                                                                              |
| --- | ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| Q1  | CONTRADICTS | Reads `AGENTS.md` by default (spec) vs only when `context.fileName` lists it (facet record)                                                                                                                             | `issues/2026-12-10-qwen-code-md-and-the-capability-record-disagree-on-whether-qwen-reads-agents-md-by-default.org` |
| Q2  | DIFFERS     | "Launcher delivers none of these" while it writes settings, approval mode and hooks                                                                                                                                     | `issues/2026-12-10-qwen-code-md-says-the-launcher-delivers-no-settings-or-hooks-but-it-writes-both.org`            |
| Q3  | CONTRADICTS | "GREEN on both SSH paths, Known Limitations: None"                                                                                                                                                                      | `issues/2026-12-10-qwen-recording-notes-claims-green-on-both-ssh-paths-with-no-known-limitations.org`              |
| Q4  | DIFFERS     | Spec says qwen relaunches its Node runtime; the launcher sets `QWEN_CODE_NO_RELAUNCH=true`                                                                                                                              | not filed (low; describes upstream behaviour)                                                                      |
| Q5  | DIFFERS     | Recording notes list `/compatible-mode/v1/completions`; the remote path policy does not allow it (matches `Remote-LLM-Proxy-Goose-Qwen-Copilot.md`)                                                                     | not filed (low)                                                                                                    |
| Q6  | UNSPECIFIED | Launch flags (`--auth-type openai`, `--openai-base-url`, `--openai-api-key`, `--allowed-tools "*"`, `--input-format text`), env (`QWEN_DEFAULT_AUTH_TYPE`, `OPENAI_*`), key lookup order, writer default version 0.19.9 | not filed                                                                                                          |

### Zai-ZCode.md

About 16 requirements are planned in open milestones (M3, M14, M15, M17, M18, M20, M21) and are not findings.

| #   | Class              | Finding                                                                                                                                                                                                                                                                             | Issue                                                                                                     |
| --- | ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| Z1  | MISSING (security) | No stray `.env` guard, though M2 marks it implemented                                                                                                                                                                                                                               | `issues/2026-12-10-zcode-launches-have-no-stray-env-guard-though-m2-marks-it-implemented-security.org`    |
| Z2  | DIFFERS            | `--output-format json/stream-json/basic-text` without `--non-interactive` opens the TUI                                                                                                                                                                                             | `issues/2026-12-10-ah-zcode-output-format-json-without-non-interactive-opens-the-tui.org`                 |
| Z3  | MISSING            | Goal-mode entry not in the mode table; obligation 6 marked done                                                                                                                                                                                                                     | `issues/2026-12-10-zcode-goal-mode-entry-is-not-in-the-mode-table-though-obligation-6-is-marked-done.org` |
| Z4  | DIFFERS            | Session writer copies a live WAL store with `fs::copy`, not the backup API                                                                                                                                                                                                          | `issues/2026-12-10-the-zcode-session-writer-copies-a-live-wal-store-file-by-file.org`                     |
| Z5  | DIFFERS            | A desktop `zcode` refused at the version probe is still launched                                                                                                                                                                                                                    | `issues/2026-12-10-a-desktop-zcode-refused-at-the-version-probe-is-still-launched.org`                    |
| Z6  | DIFFERS            | `--zcode-model` applies only with `--llm-api`                                                                                                                                                                                                                                       | already recorded: M6 Deviations                                                                           |
| Z7  | DIFFERS            | Stale status: spec says "implementation in progress (M5)", M5-M13 are done; milestone says StructuredChoice "provisional", spec says not                                                                                                                                            | not filed (low)                                                                                           |
| Z8  | UNSPECIFIED        | Endpoint launch with the caller's home refused; 9 `ZCODE_*` vars stripped; provider id `agent-harbor`, placeholder key, default model `glm-5.3`; `.zcode/`-confined tar export; hooks are `command` type with `\|\| true` and 10 s / 30 s timeouts (spec describes `process` hooks) | not filed                                                                                                 |

## Could not check

- Upstream product facts (VS Code `code --command`, Cline/Kilo/Roo command
  IDs, Cody versions and flags): this audit made no network access.
- Whether nix packages build on each platform (no builds).
- The vendored ACP docs (`content.mdx`) are not in a fresh clone.
- Upstream agent sources (`third-party/`) are not in the checkout: Prompt-Caching's
  cited agent source lines and ZCode/Qwen upstream facts were taken from the specs.
- Measured results (fork matrix, cache probe runs, real-binary launches) would need
  test runs, which this audit did not do.
- The archive of closed issues (`git log -S -- issues/`) could not be searched
  fully: the checkout is a blob-less partial clone and the pickaxe triggers
  remote blob fetches. Open `issues/`, `milestones/` and the cross-session
  `audit-claim` ledger were searched for every finding.
- Session-Forking: only the Claude writer was checked entry by entry; the Gemini,
  Qwen, goose, OpenCode and Grok writers were not.
- ZCode: whether a headless run's success is judged from its events rather than
  its exit status was not traced.
