# Spec-vs-implementation audit ah-3p-b: specs/3rd-Party-Agents/[G-O]\*.md

<!-- cspell:words Populator stopcancelled bypasspermissions connectx confdir -->

Audited at `agents` @ 0abed1535a (2026-12-10). Issues were filed at 644311274d,
where none of the cited code had changed. Every finding comes from reading the
code; nothing was built or run.
Session: high-mem-server:audit-ah-3p-b@cloud-mgr, managed by audit-mgr. Branch: `audit/ah-3p-b-1210`.
Six Opus sub-agents audited one group of specs each. The coordinator merged
their findings, removed duplicates, and re-checked every high- and
medium-severity finding against the code before filing it.

## Sections audited (20 of 20)

| Group | Specs                                                                                                                        |
| ----- | ---------------------------------------------------------------------------------------------------------------------------- |
| g1    | Gemini-CLI.md, Gemini-Recording-Notes.md                                                                                     |
| g2    | GitHub-Copilot-CLI.md, GitHub-Copilot-Coding-Agent.md, GitHub-Copilot-Recording-Notes.md, Goose.md, Goose-Recording-Notes.md |
| g3    | Grok-Build.md, Grok-Recording-Notes.md, Groq-Code-CLI.md                                                                     |
| g4    | Jules-Cloud.md, Kimi-Code.md, MiniMax-Code.md, OpenAI-Codex-Web.md                                                           |
| g5    | Muse.md, Monitoring-Transport-Trust-and-Proxy-Research.md                                                                    |
| g6    | OpenAI-Codex-CLI.md, OpenCode.md, OpenCode-Recording-Notes.md, OpenHands.md                                                  |

## Totals (after merging duplicates)

- Issues filed: 31 (1 security): 19 DIFFERS, 2 MISSING, 10 CONTRADICTS. One file per defect, each with a claim in `~/audit-mgr/claims.tsv`.
- UNSPECIFIED: 20, listed under each group. None was filed as an issue.
- Already recorded, so not filed again: Gemini `GEMINI_CLI_TRUST_WORKSPACE` (2026-12-04 security issue); Jules parallel submission returning one id (2026-12-04); MiniMax `MAVIS_REGION` never set (2026-11-30).
- MISSING but acknowledged by a spec or milestone, so not filed: about 15, listed under each group. Most are Muse M6-M14 and MiniMax M20, plus cloud agents being disabled in `ah task`.

## Changes the coordinator made to the sub-agents' findings

- `--strict-output-spec`: g1 and g2 both drafted it, and g6 found it too. It is filed once, as `issues/2026-12-10-strict-output-spec-is-parsed-but-never-read.org`, which covers Gemini, Copilot, Goose, Codex and OpenCode.
- Muse `ah muse` TUI approvals: reclassified from DIFFERS (medium) to CONTRADICTS (low). The code follows `specs/CLI/direct-launchers.md:401`; Muse.md is the stale side.
- Gemini MCP in the host home: reported to audit-mgr as a security finding and filed with a `-security` suffix.

## Notes for other audits

- The repo's `issues/` use `.org`. Resolved issues stay in the folder with `status: resolved` instead of being deleted.
- `git log -S` over `issues/` timed out on high-mem-server. Duplicates were checked with `rg` over `issues/` and `milestones/` at the tip, plus `audit-claim`.

---

## Ledger g1: Gemini-CLI.md + Gemini-Recording-Notes.md (agents @ 0abed1535a)

### Counts

- specs/3rd-Party-Agents/Gemini-CLI.md: 37 checked. OK 28, DIFFERS 3, MISSING 1, MISSING(ack) 0, UNSPECIFIED 4, CONTRADICTS 1
- specs/3rd-Party-Agents/Gemini-Recording-Notes.md: 4 checked. OK 4; nothing else.

### Non-OK findings

- CONTRADICTS | Gemini-CLI.md:113 vs Shared-Agent-Configuration/README.md:352-357 | crates/ah-agents/src/gemini.rs:1147 | host-home launch merges MCP servers (trust=true when non-interactive) into the operator's real ~/.gemini/settings.json and never removes them. Skills and hooks have the no-session-private-location guard; MCP does not | 2026-12-10-host-home-gemini-launches-write-mcp-servers-into-the-operators-real-gemini-settings-security.org
- DIFFERS (high) | Gemini-CLI.md:114 | gemini.rs:234-247 | configure_mcp_servers turns an unparseable settings.json into {} and writes it back, losing every existing setting (the hook merger refuses the same input) | 2026-12-10-gemini-mcp-setup-replaces-an-unparseable-settings-json-with-an-empty-one.org
- MISSING (medium) | Gemini-CLI.md:382, Output-Modes.md:48 | crates/ah-cli/src/agent/start.rs:3935 | --strict-output-spec is parsed and never read; REST OutputConfig has no strict field; Gemini stream-json silently falls back to json | 2026-12-10-strict-output-spec-is-parsed-but-never-read.org
- DIFFERS (low) | Gemini-CLI.md:408-411 | crates/ah-core/src/agent_catalog.rs:500-522 | spec says model discovery uses a known-model list plus a Vertex catalog query; the catalog has one model and default_model "default" is not in the list | 2026-12-10-gemini-model-discovery-claims-a-known-model-list-and-vertex-catalog-query-that-do-not-exist.org
- DIFFERS (low) | Gemini-CLI.md:337,366,369 | gemini.rs:1322-1331 | spec says the non-interactive prompt goes positional or with -p; the launcher feeds it on stdin from <home>/.gemini/agent-harbor-prompts | 2026-12-10-gemini-non-interactive-launch-passes-the-prompt-on-stdin-not-as-the-documented-positional-argument.org
- UNSPECIFIED | gemini.rs:267-268 | the McpTransportType::Local transport is written as a stdio server (command/args/cwd); the spec lists only stdio/http/sse
- UNSPECIFIED | gemini.rs:1362 | --output-format text is passed explicitly on every text launch; spec row says "(default)" (harmless)
- UNSPECIFIED | gemini.rs:656-680 | on Windows, the ah-windows-exit-race.cjs preload is written into <home>/.gemini and prepended to NODE_OPTIONS, including in host home
- UNSPECIFIED | gemini.rs:1065-1074 | in isolated home, auth type is chosen as api_server -> PROXIED_AUTH_TYPE, else api key -> gemini-api-key, else GOOGLE key -> vertex-ai, and written as security.auth.selectedType
- (note) gemini.rs:1222 GEMINI_CLI_TRUST_WORKSPACE=true for non-interactive: already recorded, issues/2026-12-04-headless-gemini-launches-trust-the-whole-workspace-...-security.org

### OK groups

- MCP (Gemini-CLI.md:100-149), gemini.rs:226-340, tests 2591-2940:
  - config read from AgentLaunchConfig.mcp_servers;
  - fields name/command/args/url/env/headers carried;
  - timeout defaults to 600000;
  - http written as httpUrl, sse as url, stdio as command/args/cwd/env;
  - trust = !interactive;
  - existing servers are kept (valid JSON) and a server with the same name is updated;
  - --allowed-mcp-server-names lists only the new servers;
  - multiple servers are supported.
- Hooks (Gemini-CLI.md:199): PreCompress compaction and AfterTool notification are merged into the session home's settings.json only. Compaction fails the launch in host home; notification degrades with a warning (gemini.rs:1079-1140, 685-748).
- Skills (Gemini-CLI.md:427-430):
  - supports_skills() true (gemini.rs:980);
  - session home gets <home>/.gemini/skills/<name>/SKILL.md;
  - host home writes nothing and warns no-session-private-location (gemini.rs:1157-1177; tests 3180, 3206);
  - the Extensions translator's skills go to .agents/skills (extensions_translate.rs skills_root_for);
  - the MCP facet goes through the launcher.
- Credentials (Gemini-CLI.md:255-294):
  - the Google login is a non-rotating, shareable LongLivedIssuedToken (ah-credentials kind.rs:14-27, 118-120);
  - the proxy serves a placeholder gemini-google login (held_placeholder.rs:121-123; remote_llm_proxy.rs).
- Start-up: interactive launches use --prompt-interactive=; --model is passed through; yolo maps to --approval-mode yolo.
- Output mapping: json -> -o json; stream-json -> json with a warning; basic-text -> text.
- Session store (Gemini-CLI.md:451-534):
  - store_layout.rs non_session_store_file marks .project_root, logs.json and checkpoint-\*.json with reasons project-root-marker, prompt-log and chat-checkpoint;
  - not-a-session:/duplicate-copy in ah-cli session_file_audit/discovery.rs;
  - legacy_session_document_records, GeminiRecordReader and GeminiNoEventReason exist with the six names in the table.
- Recording notes:
  - the MITM AllowlistPopulator gets run_shell_command from Gemini functionCall and inserts it before releasing the bytes (llm-api-proxy mitm.rs:6992-7090);
  - the native Gemini wire goes through GOOGLE_GEMINI_BASE_URL (gemini.rs:1238);
  - no Gemini ACP launch path (only a test fixture string in agent_launchers.rs:9160).

### Could not check

- Credential-switching measurements and the M6 proxy-side substitution (these need live Google accounts and runtime).
- The runtime behaviour behind the Recording-Notes GREEN status: the shim routing only the matched command, local probe helpers, and that recording works end to end.
- Whether Gemini CLI 0.68 accepts comments in settings.json. That would widen the impact of the settings-wipe finding. There is no upstream source in the repo.
- Whether Gemini CLI honours settings-file hooks (compaction/notification) in an interactive launch of an untrusted folder. Code comment says no.

## Ledger g2 (ah-3p-b) -- Copilot CLI / Copilot Coding Agent / Copilot Recording Notes / Goose / Goose Recording Notes @ 0abed1535a

### Counts

| Spec                              | checked | OK  | DIFFERS | MISSING                           | MISSING(ack) | UNSPECIFIED | CONTRADICTS   |
| --------------------------------- | ------- | --- | ------- | --------------------------------- | ------------ | ----------- | ------------- |
| GitHub-Copilot-CLI.md             | 22      | 20  | 0       | 1                                 | 0            | 3           | 1             |
| GitHub-Copilot-Coding-Agent.md    | 4       | 2   | 0       | 0                                 | 2            | 1           | 0             |
| GitHub-Copilot-Recording-Notes.md | 3       | 3   | 0       | 0                                 | 0            | 1           | 0             |
| Goose.md                          | 12      | 9   | 2       | 1 (same defect as Copilot strict) | 0            | 3           | 0             |
| Goose-Recording-Notes.md          | 5       | 3   | 0       | 0                                 | 0            | 0           | 2 (one draft) |

### Non-OK findings

- MISSING | GitHub-Copilot-CLI.md:319, Goose.md:263 (also Output-Modes.md:48) | crates/ah-cli/src/agent/start.rs:3935 | --strict-output-spec parsed, never read; unsupported output always falls back with a warning | 2026-12-10-strict-output-spec-is-parsed-but-never-read.org (merged)
- CONTRADICTS | GitHub-Copilot-CLI.md:275 vs :302/:316 | crates/ah-agents/src/copilot.rs:553 | basic-text -> -p vs basic -> default interactive; code adds no flag | 2026-12-10-copilot-cli-md-maps-basic-text-to-prompt-mode-in-one-table-and-to-interactive-in-the-other.org
- DIFFERS | Goose.md:216-218,250-254,259,325 | crates/ah-agents/src/goose/mod.rs:580 | spec says no JSON output; launcher passes --output-format json/stream-json; prompted interactive uses run --interactive not session | 2026-12-10-goose-md-output-mapping-says-json-unsupported-but-the-launcher-passes-output-format-json.org
- DIFFERS | Goose.md:116 | crates/ah-agents/src/notification_capability/tui.rs:198 | "AH does not install Goose hooks yet"; launcher installs UserPromptSubmit/Stop plugin hooks | 2026-12-10-goose-md-says-agent-harbor-installs-no-goose-hooks-but-the-launcher-installs-turn-hooks.org
- CONTRADICTS | Goose-Recording-Notes.md:11-13,30-31,40 vs Goose.md:59 | crates/ah-agents/src/goose/session_writer.rs:4 | <session-id>.jsonl + name/input/toolRequestId vs sessions.db v15 + toolCall/toolResult; also profiles.yaml (:107) vs config.yaml (Goose.md:93) | 2026-12-10-goose-recording-notes-describe-a-per-session-jsonl-format-the-code-treats-as-legacy.org
- MISSING(ack) | GitHub-Copilot-Coding-Agent.md:112-139 | crates/ah-cli/src/cloud_coding.rs, crates/cloud-providers/src/copilot.rs | "Agent Harbor would" create+assign an issue via API, `--agent github-copilot-cloud`; real agent is `cloud-copilot` (browser automation start_url github.com/copilot); follow-cloud-task exists | acknowledged (spec is conditional "would")
- UNSPECIFIED | GitHub-Copilot-CLI.md | copilot.rs:451,503-524 | launcher always adds --no-auto-update; non-interactive adds --add-dir <workdir> and --stream off (also BYOK interactive) | no draft
- UNSPECIFIED | GitHub-Copilot-CLI.md:115 | copilot.rs:528-534 | --allow-all-paths only when config.unrestricted; non-interactive gets --allow-all-tools regardless | no draft
- UNSPECIFIED | GitHub-Copilot-Recording-Notes.md:16-20 | crates/ah-domain-types/src/agent.rs:452,559; ah-cli/src/common_agent_flags.rs:1097 | Copilot ACP works only via `--agent acp --acp-agent-cmd "copilot --acp"`; `--agent copilot --acp` bails "not supported" and acp_binary_name comment says "Placeholder - no ACP support yet" | no draft
- UNSPECIFIED | Goose.md:236-240 | goose/mod.rs:497 | GOOSE_MODE=approve unless --unrestricted, even for headless `goose run` (stdin null) | no draft
- UNSPECIFIED | Goose.md:219 | goose/mod.rs:540,545-567 | run branch always adds --no-profile; --no-session dropped when AH_PRESERVE_NATIVE_SESSION_FILES or a resume | no draft

### OK (grouped)

- Copilot launch env: HOME/USERPROFILE/COPILOT_HOME=<home>/.copilot (copilot.rs:459-461, test_prepare_launch_publishes_the_real_cross_platform_copilot_home); --model + COPILOT_MODEL; non-interactive --prompt + --allow-all-tools + COPILOT_ALLOW_ALL=true; interactive prompt via --interactive.
- Copilot hooks: TurnHookFormat::Copilot writes $COPILOT_HOME/hooks/agent-harbor-turns.json {version:1, userPromptSubmitted/agentStop, bash, timeoutSec}.
- Copilot MCP: <home_dir>/mcp-config.json, tools default ["*"], custom tools preserved, --additional-mcp-config @path, omitted when no servers (tests in copilot.rs); Extensions facet MCP Unverified, skills Supported at .agents/skills (config_facet_records.rs:844,964; extensions_translate.rs skills_root_for).
- Copilot skills: supports_skills()=true, writes <home>/.copilot/skills/<name>/SKILL.md; --use-desktop-skill flag exists.
- Copilot creds: credential_paths .config/gh/hosts.yml + .copilot/config.json; placeholder "openshell:resolve:env:" (ah-credentials copilot_login.rs:50); --disable-builtin-mcps (remote_llm_proxy.rs:2369); not in switch-strategy table (switch_strategy.rs:153).
- Copilot JSON/stream-json fallback to text with warning (copilot.rs:546-549); resume matrix test and recovery registry entry (registry.rs:1484-1535) as cited; ah agent models/start --agent copilot (alias "copilot").
- Copilot Recording Notes: ACP authenticate implemented (acp_session.rs:1384-1445), copilot-login terminal-auth handled, remote_agent_matrix_copilot_real_agent_over_ssh ignored with the documented credential reason.
- Copilot Coding Agent: `ah agent follow-cloud-task` exists (cloud_coding.rs:255,4607); CloudCopilot agent exists.
- Goose: recovery registry recipe `session --resume --session-id <id>` (registry.rs:1813-1860); supports_skills() false and skill facet Unverified (config_facet_records.rs:877); GOOSE_CA_CERT_PATH and GOOSE_DISABLE_KEYRING in remote proxy (remote_llm_proxy.rs:2332,2732,2837); M1 switch strategy for goose (switch_strategy.rs:153,712-719); non-interactive `run --text` + --no-session; GOOSE_PROVIDER/GOOSE_MODEL env + --provider/--model; credential_paths config.yaml; docs/research/Tools/SessionFileExperiments/goose.py exists; ah agent models/start --agent goose.
- Goose Recording Notes: ACP support (supports_acp Goose; `goose acp`), remote_agent_matrix_goose_real_agent_over_ssh exists (ah-cli/tests/remote_agent_matrix.rs:4234), developer\_\_shell/text_editor tool names known to tool profiles and watcher.

### Could not check

- Whether Copilot honours --additional-mcp-config on a current release (spec itself marks unverified; needs a live binary).
- Whether the pinned goose accepts --output-format json/stream-json (runtime).
- Copilot "basic mode stays running for follow-up prompts" (GitHub-Copilot-CLI.md:316) -- runtime behaviour.
- Goose Recording-Notes tool-name mapping to Bash/Read/Write/Edit in AHR conversion -- not traced end to end.
- `git log -S` dedup over issues/ timed out (>100 s) for 'strict-output' and 'Goose-Recording-Notes'; rg over issues/ and audit-claim check found nothing.

## Ledger g3 (ah-3p-b): Grok-Build.md, Grok-Recording-Notes.md, Groq-Code-CLI.md @ 0abed1535a

### Counts

| Spec                    | checked | OK  | DIFFERS | MISSING | MISSING(ack) | UNSPECIFIED | CONTRADICTS                |
| ----------------------- | ------- | --- | ------- | ------- | ------------ | ----------- | -------------------------- |
| Grok-Build.md           | 32      | 22  | 4       | 0       | 0            | 4           | 2                          |
| Grok-Recording-Notes.md | 6       | 5   | 1       | 0       | 0            | 0           | (shares 1 with Grok-Build) |
| Groq-Code-CLI.md        | 2       | 0   | 1       | 0       | 0            | 0           | 0                          |

(Groq-Code-CLI.md is otherwise a description of the upstream tool; AH has no Groq launcher.)

### Non-OK findings

- DIFFERS | Grok-Build.md:322-323, :291-294; direct-launchers.md:389-400 | crates/ah-agents/src/grok.rs:792-821 (TUI branch; apply_automation_flags :603) | interactive TUI never gets --always-approve (nor --permission-mode bypassPermissions); host-home `ah grok` TUI runs with the caller's permission mode | 2026-12-10-grok-interactive-tui-launch-never-gets-always-approve.org
- DIFFERS | Grok-Build.md:700 | crates/ah-core/src/session_forker.rs:1902-1958 | fork writer writes empty updates.jsonl/rewind_points.jsonl + synthesized summary, spec says it copies them aligned | 2026-12-10-grok-fork-writer-writes-empty-updates-and-rewind-points.org
- DIFFERS | Grok-Build.md:1603 | crates/ah-recovery-capability/src/registry.rs:1938; binary_resolver.rs:634 | "no AH_GROK_BINARY override" quirk is stale | 2026-12-10-grok-live-upgrade-quirk-says-no-ah-grok-binary-override.org
- DIFFERS | Grok-Build.md:46, :346 | agent_types.rs:466; agent_catalog.rs:964; grok.rs tests | acp_binary_name() and test_grok_prepare_launch_noninteractive do not exist | 2026-12-10-grok-build-spec-names-code-symbols-that-do-not-exist.org
- CONTRADICTS | Grok-Build.md:118-122 vs :1596, Agent-Notification-Channel.md:3301 | notification_capability/tui.rs:213-215 | 1.0.77 "full event set" omits StopCancelled | 2026-12-10-grok-build-hook-event-list-omits-stopcancelled.org
- CONTRADICTS | Grok-Build.md:1445-1448,1459,1504 vs Grok-Recording-Notes.md:22-24,39, Fault-Injection…md:238, Grok-Build.md:1039 | llm-api-proxy/src/main.rs:5098-5133 | native LD_PRELOAD connect-redirect prescribed for a static-pie grok | 2026-12-10-grok-transparent-capture-policy-prescribes-ld-preload-redirect-for-static-pie-grok.org
- DIFFERS | Grok-Recording-Notes.md:46-53 | crates/ah-cli/src/agent/start.rs:10330-10392 | "in-process FS interposition not wired" is stale: hybrid H5 path wired, default refuses | 2026-12-10-grok-recording-notes-say-static-grok-fs-interposition-is-not-wired.org
- DIFFERS | Groq-Code-CLI.md:222,226 | flake.nix:148 | no nix-ai-tools input, no groq package | 2026-12-10-groq-code-cli-spec-claims-a-flake-package-that-does-not-exist.org
- UNSPECIFIED | Grok-Build.md:1116 | grok.rs:582-586 | adapter also sets GROK_API_BASE_URL and GROK_MODELS_BASE_URL (only LLM-Request-Capture.md:370 names them) | no draft
- UNSPECIFIED | Grok-Build.md:1118,1134 | grok.rs:582-586 vs :631-635 | headless/TUI --llm-api never redirects api.x.ai (no GROK_XAI_API_BASE_URL); ACP passes --xai-api-base-url | no draft
- UNSPECIFIED | — | grok.rs:353-416 (write_proxy_model_config) | --llm-api writes [endpoints] models_base_url and [model.<id>] {base_url, api_backend="responses", env_key="XAI_API_KEY"} into the managed config.toml | no draft
- UNSPECIFIED | — | grok.rs:300-314 | under transparent capture an API-key launch with no base URL is pinned to <https://cli-chat-proxy.grok.com/v1> | no draft
  (Also noted in the fork draft: fork summary.json current_model_id is the recorded model, not the configured [models] default that GrokSessionStore stamps.)

### OK (grouped)

- Grok-Build: ACP launch `grok agent [--no-leader] [--always-approve] [-m] [--cli-chat-proxy-base-url --xai-api-base-url] stdio` (grok.rs:714-747, acp.rs:177-208, agent_catalog.rs:964); ApiStyle::OpenAi + `agent stdio` in the scenario harness (agent_types.rs:466,643).
- Synthetic home: GROK_HOME=$home/.grok, MINIMAL_CONFIG_TOML matches spec, written only when absent; host-home launch writes nothing (grok.rs:474-518; test host_home_launch_never_writes_the_callers_grok_home); fixtures tests/fixtures/grok/{auth.json,config.toml}.
- Session settings: --max-turns only from agent-config/AH_GROK_MAX_TURNS, --no-subagents/GROK_MEMORY only from settings (grok.rs:617-629, 758-769; agent_config_sac_m7.rs).
- Headless/TUI mapping: -p + --cwd + --output-format plain|json|streaming-json; basic-text -> --no-alt-screen; prompt required for headless (grok.rs:748-821).
- Proxy env: --llm-api -> GROK_CLI_CHAT_PROXY_BASE_URL; XAI_API_KEY from credential role / api_key / env.
- Credentials: credential_paths .grok/auth.json + .grok/config.toml; auth.json copied 0600; get_user_api_key XAI_API_KEY (then GROK_CODE_XAI_API_KEY) before auth.json api_key/access_token/key; login/import/API-key acquisition (grok.rs:929-1030); managed homes agents/grok/<account>/<executor> (lineage.rs).
- Sessions: cwd encoding %2F (agent_paths.rs:329); AHR import writes chat_history+summary under fresh UUIDv7, stamps [models] default, inserts one index row, refuses taken ids, creates no index (session_store.rs:447-547, session_resume_archived.rs:566); fork resumes by UUID under encoded cwd.
- Proxy/MITM: Grok tool profile lowercase + archived names (tool_profiles.rs:2607); inference host classification cli-chat-proxy.grok.com/api.x.ai (mitm.rs:5880); trust env curl bundle only, no NODE_EXTRA_CA_CERTS (trust_env.rs:84); --no-monitoring -> event_fusion session-files-only (start.rs:20511).
- Credential switching M1': token_expired body and auth.json.lock flock (switch_shim.rs:1491-1504).
- Turn hooks Stop/StopFailure/StopCancelled (tui.rs:213-215); cited tests/recipes exist (real_grok_with_telemetry_completes_its_turn_on_a_held_login, test_session_supervision_native_resume_history_matrix, just test-mitm-grok, probe-agent-credential-reload(-all)/fault-matrix, grok-install-note).
- Grok-Recording-Notes: static-supervise gate = remote routing AND AH_CMDTRACE_ALLOWLIST_SOCKET AND LD_PRELOAD-immune (pty_running_agent.rs:982-999, llm-api-proxy main.rs:4562); rewrite to `ah agent record --passthrough`; dynamic agents unchanged; shell tool name run_terminal_command.

### Could not check

- Runtime behaviour of real grok (static-pie linkage of the pinned binary, whether native redirect alone captures it, macOS hang at Grok-Build.md:1161, ACP/headless proxy completion).
- EventFusionBuffer Grok chat_history/updates de-duplication (Grok-Build.md:747-812) not traced through ah-recorder.
- Live-account items (OAuth/device login, auth.json watcher, credential-switch measurements).
- Static supervisor x86_64-only claim and "403 execs caught / 1 routed" measurement.

## Ledger g4 (ah-3p-b) — Jules-Cloud, Kimi-Code, MiniMax-Code, OpenAI-Codex-Web @ 0abed1535a

### Counts

| Spec                | checked | OK  | DIFFERS | MISSING              | MISSING(ack) | UNSPEC | CONTRADICTS                 |
| ------------------- | ------- | --- | ------- | -------------------- | ------------ | ------ | --------------------------- |
| Jules-Cloud.md      | 12      | 9   | 0       | 0                    | 2            | 0      | 1                           |
| Kimi-Code.md        | 5       | 5   | 0       | 0                    | 0            | 0      | 0                           |
| MiniMax-Code.md     | 46      | 37  | 1       | 1 (already recorded) | 3            | 3      | 1                           |
| OpenAI-Codex-Web.md | 6       | 3   | 0       | 0                    | 1            | 0      | 1 (shared with Jules draft) |

### Non-OK findings

- CONTRADICTS | Jules-Cloud.md:118,128,133; OpenAI-Codex-Web.md:163,179 vs CLI/task.md:517,544; Claude-Code-Web.md:100 (CLD-AREQ20, tip e18b6a06a) | cloud_coding.rs:166-178,4705; task.rs:3031; agent.rs:325 | the specs use `jules-cloud`/`codex-web` and `ah task cloud submit`. The CLI spells them `cloud-jules`/`cloud-codex`, rejects all cloud agents, has no `ah task cloud`, and `follow-cloud-task` rejects codex | 2026-12-10-jules-cloud-and-codex-web-specs-name-agent-spellings-and-commands-the-cli-does-not-have.org
- MISSING(ack) | Jules-Cloud.md:128-139 | jules-cloud-adapter.ts submitTask | parallel returns one session id; N>5 not refused | already recorded: issues/2026-12-04-jules-parallel-submission-returns-one-session-id-of-the-n-sessions-it-starts.org
- MISSING(ack) | Jules-Cloud.md:111-150; OpenAI-Codex-Web.md:156-186 | task.rs:3031 | `ah task` integration for the cloud agents is disabled for this release (CLI/task.md:517); Codex web automation is "Pending — Not yet started" (milestones/Cloud-Providers/Codex.status.md) | acknowledged
- CONTRADICTS | MiniMax-Code.md:488-495 vs Account-Onboarding.md:144-152 | onboarding.rs:143; opencode.rs:114 (stale doc comment) | the key is now sealed under `minimax-coding-plan`, but Account-Onboarding still says `minimax` | 2026-12-10-account-onboarding-still-says-a-minimax-token-plan-key-is-sealed-under-the-opencode-member-minimax.org
- DIFFERS | MiniMax-Code.md:521-525,280 | minimax_code.rs:295-297 (config_yaml) | a restricted launch keeps a `permissionMode: bypassPermissions` that an earlier unrestricted launch wrote into a reused or managed home, so TUI/ACP skip approvals | 2026-12-10-a-restricted-minimax-code-launch-keeps-bypasspermissions-left-in-a-reused-home.org
- MISSING | MiniMax-Code.md:658-664 | minimax_code.rs apply_env | MAVIS_REGION is never set and `--region` is never passed | already recorded: issues/2026-11-30-the-minimax-code-adapter-never-sets-mavis-region-...org
- MISSING(ack) | MiniMax-Code.md:739-742 | agent_types.rs:760 (test-only skip) | `ah minimax-code` does not refuse a recorded 0.7.6 launch; the matrix row skips instead of asserting | acknowledged: MiniMax milestones.org:433 (M20)
- MISSING(ack) | MiniMax-Code.md:667-678 | minimax_code.rs parse_output | indeterminate-run recording and the no-replay rule are not implemented | acknowledged: MiniMax milestones.org:349
- MISSING(ack) | MiniMax-Code.md:729-734 | capabilities.rs:1489 resolve_mode_entry | only Plan (`/plan on`) is recorded; permission modes, Alt+M, Shift+Tab and /goal are not | acknowledged: Agent-Capability-Model CM1
- UNSPECIFIED | — | minimax_code.rs:858-916 export_session | the archive includes `.minimax/auth/**` OAuth tokens and `config.yaml` plaintext keys, against the adapter's own "never copy the login" rule. No production caller today
- UNSPECIFIED | — | minimax_code.rs:298-304 | an endpoint launch's `custom_provider`/`defaultModel` persists in a reused home for later launches without an endpoint (noted in the DIFFERS draft)
- UNSPECIFIED | — | modes.rs:230-241 vs capabilities.rs:827 | the default-mode descriptor says `question_available: true` for VersionScope::Any, while the capability before 0.7.6 has no question tool
- claimed by 3p-a | Cloud-Coding-Agents-Summary.md:21 | — | the matrix says Claude Code has no CLI for cloud tasks while its text uses `claude --cloud` | not drafted

### OK groups

- Jules: the adapter runs `jules remote new --repo --session [--parallel]`, `remote status/list/pull --session`, `auth status` and `--version`. It parses text output (session id, status, branch, PR URL). follow-cloud-task polls status, prints the PR and branch on completion, and maps the `ses_` prefix to jules. The spec's issue link exists.
- Kimi: no `AgentSoftware` variant, no adapter, no facets (the note's claims hold). The SAC Delivery anchor and rule 1 (`KIMI_CODE_HOME`) exist, and so do the survey doc and the template.
- MiniMax, adapter:
  - Data dir and environment: HOME/USERPROFILE/MINIMAX_DATA_DIR are set; MAVIS_DATA_DIR/MAVIS_PROFILE/MCODE_CONFIG_DIR/MAVIS_ACCESS_TOKEN/MCODE_PROVIDER_API_KEY are stripped.
  - config.yaml: `custom_provider` shape and `defaultModel` match, `dataContribution` defaults to false, the file is written 0600. A host-home launch with an endpoint or MCP servers is refused.
  - mcp.json uses the `mcpServers` key (stdio/http/sse).
  - The hook plugin goes in `plugins/agent-harbor` (PostToolUse `Bash|Write|Edit`, Stop/UserPromptSubmit).
  - Modes: TUI/exec/acp. exec passes `--cwd --permission smart|full --output-format`. The output-format mapping (text/basic-text→text, json, stream-json) and the `--non-interactive`→exec smart mapping match.
  - Other: version parse, credential_paths, copy_credentials refused, get_user_api_key reads MCODE_PROVIDER_API_KEY.
- MiniMax, wiring and CLI: `ah minimax-code` with alias `mcode`; the `AH_MCODE_BINARY` override; the health check exists.
- MiniMax, REST and cloud: the REST key goes via `MINIMAX_CODE_API_KEY_ROLE` env, not argv. A cloud VM launch is refused (executor.rs:2400-2410).
- MiniMax, OpenCode path: `minimax-coding-plan` / `minimax-cn-coding-plan` members, the region companion (global|cn), `OPENCODE_COLLECTOR_KEYS` and `CODING_PLAN_OPENCODE_MEMBERS` read both ids, `provider_env_keys` gives `MINIMAX_API_KEY` for all 4 ids, and `opencode_policy_model_for_provider` returns `<member>/MiniMax-M3`.
- MiniMax, packaging: `nix/agent-versions.nix` (default 0.7.6; window 0.7.6–0.7.9), `nix/npm/minimax-code/<v>` locks, `agent-requests/minimax-code/{0.7.6,0.7.7,0.7.8}`, check-agent-archive-coverage.py.
- MiniMax, question automation: `QuestionAgent::MinimaxCode` with label, from_name, fixture_key and software_key. The `ask_user` capability is From 0.7.6, max 4, native only. `recognize_minimax_code`, the golden screens and their README, and the matrix_native_tui rows exist.
- MiniMax, spec cross-references: the Account-Onboarding amendment for the `MinimaxCode` variant is present. The research doc anchor, the probe script and the Justfile recipe exist.
- Codex web: the `CloudCodex` variant exists, the milestone link resolves, and cloud-automation-core has the chatgpt.com/codex start URL.

### Could not check

- Live behaviour of `mcode` and `jules`, e.g. whether `exec --permission smart` overrides `config.yaml` bypassPermissions (assumed it does), or whether `jules remote new --parallel` prints N ids.
- Whether the REST path puts MCODE_PROVIDER_API_KEY into `config.env_vars`. If it does, apply_env passes it to mcode, despite spec:439 "strips the inherited variable". This needs runtime tracing of start.rs.
- The `git log -S` archive dedup over issues/ timed out on this host. I deduplicated with rg over issues/ and milestones/ instead.

## Ledger g5 — Muse.md + Monitoring-Transport-Trust-and-Proxy-Research.md (ah-3p-b @ 0abed1535a)

### 1. Counts

| Spec                                                                    | Checked | OK  | DIFFERS                    | MISSING | MISSING(ack) | UNSPECIFIED | CONTRADICTS      |
| ----------------------------------------------------------------------- | ------- | --- | -------------------------- | ------- | ------------ | ----------- | ---------------- |
| specs/3rd-Party-Agents/Muse.md                                          | 58      | 40  | 0                          | 1       | 13           | 3           | 1 (reclassified) |
| specs/3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md | 24      | 17  | 1 (6 stale claims grouped) | 0       | 0            | 1           | 1                |

### 2. Non-OK findings

- CONTRADICTS (coordinator reclassified from DIFFERS; code follows specs/CLI/direct-launchers.md:401) | Muse.md:114-115, :655-658 vs direct-launchers.md:401 | ah-agents/src/muse.rs:556-566, ah-cli/src/agent/start.rs:15085-15088 | spec says `ah muse` TUI runs `--approval-mode on-request`; the adapter always adds `--approval-mode never` + `--disable-sandbox` because `ah agent start` always sets unrestricted | 2026-12-10-muse-spec-says-ah-muse-tui-asks-approvals-but-it-runs-with-approval-mode-never.org
- MISSING | Muse.md:349-353 | ah-agents/src/muse.rs:706 (prepare_launch_mode) | "AH must record the Generation hash from `muse config status` in launch diagnostics": never done, not in any milestone | 2026-12-10-muse-launches-never-record-the-managed-config-generation-hash.org
- MISSING(ack) | Muse.md:554-558 | muse.rs:532-534 | `muse exec` gets META_API_KEY in env, not `--api-key-stdin` | acknowledged: milestone M10 deliverable (milestones:1089)
- MISSING(ack) | Muse.md:59-70 | crates/ah-agents/src/msp/ absent | MSP host client (questions/approvals/fork/compact/model list) | acknowledged: M6/M7
- MISSING(ack) | Muse.md:1044-1046 | — | schema drift guard test | acknowledged: M6 (test_msp_schema_fingerprint_matches_vendored)
- MISSING(ack) | Muse.md:1047-1048 | — | live_muse.rs | acknowledged: M14
- MISSING(ack) | Muse.md:983-1004 | request_capture.rs:199-208, agent.rs:1383-1391 (HermeticTestOnly) | Muse MITM routes + SSL_CERT_FILE/TBH_CA_CERTIFICATE injection | acknowledged: M9 (spec also says so at :1093-1095)
- MISSING(ack) | Muse.md:59-62 | session_watchers/muse.rs exists; recorder wiring absent | TUI observed via recorder session-log watcher + output matcher | acknowledged: M9, M11
- MISSING(ack) | Muse.md:1097-1100 | — | health probe; `ah agent models --agent muse` | acknowledged: M12
- MISSING(ack) | Muse.md:562-569 | — | `ah credentials add/import muse` | acknowledged: M10 + issues/2026-10-17-ah-credentials-has-no-provider-for-muse-code.org
- MISSING(ack) | Muse.md:706-713 | — | QuestionAgent::Muse, capability entries, golden screen, matrix cells | acknowledged: M8
- MISSING(ack) | Muse.md:1061-1063 | — | rolling version window (agent_versions_common.py forward capture) | acknowledged: M12
- MISSING(ack) | Muse.md:644-654 | — | production launch PATH vs nixpkgs procps hook timeout | acknowledged: M14 (spec says so)
- MISSING(ack) | Muse.md:437-442 | session_forker.rs:1851-1853 | MSP fork for Time Travel | acknowledged: M7
- MISSING(ack) | Muse.md:1069-1070 | agent.rs supports_credentials false | supports_credentials true "once M10 lands" | acknowledged: M10
- DIFFERS (6 stale claims) | Research:405-411, :463, :313-315, :177-178, :343 | ah-command-trace-shim/src/posix.rs:1829, net_redirect.rs:29-57; ah-cli/src/agent_launchers.rs:911-925, 2757, 2767-2784; scripts/mitmproxy_local_capture.py:98-100 | connectx now hooked; hostname rules exist; capture on by default; Grok/Codex now via proxy env (+codex CA); NO_PROXY value described wrongly | 2026-12-10-monitoring-transport-research-doc-states-stale-limitations-of-our-capture-code.org
- CONTRADICTS | Research §7 :157-180 + §5 :107 vs §9 :479-495 | no `agent_transport` config in crates | per-agent `monitoring_mode` config recommended vs boolean `--no-monitoring` contract adopted | 2026-12-10-monitoring-research-doc-recommends-an-agent-transport-mode-config-its-own-update-rejects.org
- UNSPECIFIED | Muse.md:590-604 | muse.rs:161-167 (MuseLaunchMode::for_config) | interactive `--output-format basic-text|json|stream-json` silently runs the TUI; spec only says "~ interactive basic-text not available" | no draft
- UNSPECIFIED | Muse.md (none) | muse.rs:94, 881-886, 996-1043 | session export archive `muse-session.tar.gz`, excludes auth.json/.auth.json.lock/runtime/, import confined to the two XDG roots | no draft
- UNSPECIFIED | Muse.md:174-192 | ah-domain-types/src/agent.rs:931-933; ah-cli/src/agent/start.rs:15352-15356 | Muse snapshot plugin only installed when continuous snapshots opted in; `has_snapshot_hooks()` false for Muse so shim snapshots are not suppressed up-front | no draft
- UNSPECIFIED | Research §9 | net_redirect.rs:63-68 | `AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED` (malformed config no longer purely fail-open when set) — documented in LLM-Request-Capture/SSH specs, not here | no draft

### OK groups

Muse.md:

- AgentSoftware catalog: cli_arg/proxy_agent_type `muse`, display "Muse Code", aliases muse/muse-code, supports_acp false (acp_args empty), supports_resume true, has_direct_launcher true + test that every direct launcher is an `ah` subcommand (agent_launchers.rs:6957), upstream_provider_id None, account-limit provider Unknown, api.meta.ai / auth.meta.com (forward-only) HermeticTestOnly, session forker Stateless/UnsupportedAgent, `ah session feature` no Muse axis, extensions facet (MCP supported, plugins unverified).
- Refusals: `ah muse --acp` (common_agent_flags.rs test acp_mode_muse_returns_error), `--cloud`, `--resume-session-file` (muse.rs:711-719), REST seeded resume (session_forker seeded_resume_recipe).
- REST executor: META_API_KEY role, endpoint via `--llm-api`/`--base-url` (executor.rs:2020, 2318-2324, 2400-2405).
- Synthetic HOME env: `HOME`, `XDG_CONFIG/DATA/CACHE_HOME`, `TBH_CREDENTIAL_BACKEND=file`, `TBH_DISABLE_TELEMETRY=1`, `CODEX_HOME`/`CLAUDE_CONFIG_DIR` inside home, `MUSE_DISABLE_APPROVAL_JUDGE=1`, `ANTHROPIC_*`/`OPENAI_*`/`OPENROUTER_*` stripped; seeded `settings.json` exact content, only written in isolated home if absent.
- Flags: --trust-workspace, --approval-judge off (TUI/exec), exec `--approval-mode never` + `--disable-reminders`, `--base-url` (TUI/exec), `-c endpoint_transport.base_url=` (serve), no `--no-foreign-personal-context`, agent-sandbox args replace launcher's `--disable-sandbox`, foreign-context via `-c context.foreign_personal_*`.
- MCP mapping (`mcp_config_overrides`): stdio/`streamable_http`, `AH_MUSE_MCP_<s>_<e>` secret leaves, SSE refused, name charset refused, mode default.
- Snapshot hook: plugin manifest (PostToolUse, `sh hooks/post-tool-use.sh`, 30000 ms), bundle under `.ah/muse-plugins/ah-snapshot`, install+approve via muse, scrubbed-env exports written into script, output discarded/failure ignored; host-home `-c hooks.PostToolUse=[…]`.
- Version parsing regex + build label; parse_output keeps last run.terminal.\*; credential_paths `.config/muse/auth.json`; copy_credentials refused.
- Referenced artefacts exist: `codex_app_server.rs`, `jsonrpc.rs`, `muse_seatbelt.rs`, `Muse-Session-File-Format.md`, `muse_capture_server.py`, `agent-requests/muse/1.4.8/*`, `muse-simple-message.yaml`, `test_muse_*` in `scenario_tests.rs`, `muse_reminder_decision_args`, `map_muse_tool_call` (`read_file`/`write_file`/`edit_file` find+replace/bash/search), mock routes `/muse-code/models|config|telemetry/{signal}`, default model `muse-test`, `test_session_supervision_native_resume_history_matrix` + `muse/native_cli@1.4.14`, session watcher path layout, fixtures with MSP fingerprint.

Research doc:

- AH_CMDTRACE_CONNECT_REDIRECTS syntax, literal IPs, localhost→127.0.0.1, IPv6 brackets, malformed→disabled, independent of AH_CMDTRACE_SOCKET.
- Tests exist: connect_redirect.rs, connect_redirect_mitm.rs::raw_tls_mitm_launcher_runs_child_under_shim_redirect_and_writes_artifacts, tests/mitmproxy_local_capture/test_mitmproxy_local_capture.py.
- `just test-mitm-{claude,codex,cursor,gemini,opencode,grok}` with modes ah|mitmproxy-local|mitmproxy-connect; AH_MITM_ALLOW_EMPTY_CAPTURE.
- raw-tls-mitm-launch: repeated --origin, --out-dir, --route, --upstream-ca-cert, --inject-node-extra-ca, --inject-curl-ca; TlsMitmProxy.
- mitmproxy_local_capture.py: paused wrapper/PID, confdir CA wait, NODE_EXTRA_CA_CERTS, flows.mitm, mitm_dump_addon.py.
- Gemini not given SSL_CERT_FILE/CURL_CA_BUNDLE (node CA only); `--no-monitoring` boolean contract; selective routing (route `backend=` only for inference endpoints).

### 3. Could not check

- All [verified]/[inferred] upstream Muse binary behaviour (needs the muse binary; descriptive, not requirements on our code).
- Q3–Q5, Q10, Q12 NEEDS-LIVE items; whether `MUSE_DISABLE_APPROVAL_JUDGE` actually disables the judge under `serve` (M6).
- Research §9 observed per-agent capture results (need live accounts / macOS Network Extension).
- Claim that MITM event stream is "equivalent to the explicit proxy event stream for the supported parser set" (needs runtime comparison).

## Ledger g6 (ah-3p-b) — OpenAI-Codex-CLI.md, OpenCode.md, OpenCode-Recording-Notes.md, OpenHands.md @ 0abed1535a

### 1. Counts (AH-facing requirements only; upstream-behaviour descriptions not audited)

| Spec                        | checked              | OK  | DIFFERS                   | MISSING                   | MISSING(ack) | UNSPEC | CONTRADICTS                  |
| --------------------------- | -------------------- | --- | ------------------------- | ------------------------- | ------------ | ------ | ---------------------------- |
| OpenAI-Codex-CLI.md         | 13                   | 10  | 1                         | 1 (claimed elsewhere)     | 0            | 0      | 1                            |
| OpenCode.md                 | 26                   | 21  | 4                         | (same strict-output item) | 0            | 0      | 1 (folded into plugin draft) |
| OpenCode-Recording-Notes.md | 8                    | 2   | 1 (covers 6 stale claims) | 0                         | 0            | 0      | 0                            |
| OpenHands.md                | 0 (all TBD/upstream) | 0   | 0                         | 0                         | 0            | 1      | 0                            |

### 2. Non-OK findings

- DIFFERS | OpenAI-Codex-CLI.md:224 | crates/ah-cli/src/agent/models.rs:86, ah-core/src/agent_catalog.rs:946 | spec says AH lists Codex models via GET /v1/models; real sources are codex-acp probe or static catalog | 2026-12-10-openai-codex-cli-spec-says-ah-discovers-codex-models-from-the-openai-models-api-but-ah-agent-models-never-calls-it.org
- CONTRADICTS | OpenAI-Codex-CLI.md:120 vs :132; :90 vs :255 | — | creds in auth.json vs "within the config file"; sessions resumable vs "stateless per invocation" | 2026-12-10-openai-codex-cli-spec-contradicts-itself-on-where-credentials-live-and-whether-sessions-persist.org
- MISSING | OpenAI-Codex-CLI.md:197, OpenCode.md:389 (Output-Modes.md:48) | crates/ah-cli/src/agent/start.rs:3935 | --strict-output-spec parsed, never read; no fallback warning | claimed by ah-3p-b (another group, Output-Modes.md:48) — not drafted
- DIFFERS (+CONTRADICTS :634) | OpenCode.md:109 | crates/ah-agents/src/opencode.rs:511, notification_capability/tui.rs:259 | spec says AH installs no OpenCode plugin; launcher writes .opencode/plugin/ah-snapshot.ts and ~/.config/opencode/plugin/agent-harbor-turns.js | 2026-12-10-opencode-spec-says-agent-harbor-installs-no-opencode-plugin-but-the-launcher-writes-two.org
- DIFFERS | OpenCode.md:641 | crates/ah-agents/src/binary_resolver.rs:636, recovery_probe.rs:128 | LU quirk "no AH_OPENCODE_BINARY override" is false | 2026-12-10-opencode-live-upgrade-declaration-says-there-is-no-ah-opencode-binary-override-but-there-is.org
- DIFFERS | OpenCode.md:601-617 (+:431,:455,:557) | nix/package-sets/tools.nix:1060, opencode-baseline.nix | opencode-local is a wrapper of nixpkgs/baseline release, no vendor/opencode submodule or flake input | 2026-12-10-opencode-spec-describes-opencode-local-as-a-build-of-a-vendor-opencode-submodule-that-does-not-exist.org
- DIFFERS | OpenCode.md:362-389 | crates/ah-agents/src/opencode.rs:761 | OpenCode launcher never reads output_format: json/basic-text not mapped (-f json / -q) | 2026-12-10-the-opencode-launcher-ignores-output-format-so-json-and-basic-text-launch-the-default-output.org
- DIFFERS | OpenCode-Recording-Notes.md:13-24,28,62-96,104-109 | crates/ah-agents/src/opencode_session/session_writer.rs:222, mod.rs:10 | notes describe sessions/\*.json/messages.jsonl, OpenAI tool_calls, shell/read_file names, no reasoning; AH uses opencode.db SQLite part rows, bash/read/edit, reasoning parts | 2026-12-10-opencode-recording-notes-describe-json-session-files-and-shell-read-file-tools-that-agent-harbor-does-not-use.org
- UNSPECIFIED | OpenHands.md (no AH support stated) | crates/ah-rest-server/src/handlers/capabilities.rs:66 | REST list_agents hard-codes "openhands" (plus codex, claude-code) though AgentSoftware has no OpenHands variant; route to REST-API area | not drafted

### OK groups

- Codex: output mapping (text default; basic-text/non-interactive -> exec; json & stream-json -> exec --json, codex.rs:2069,2338); --full-auto removal handled (codex.rs:2254); skills written to $CODEX_HOME/skills (codex.rs:2386), supports_skills()=true (codex.rs:1944), Extensions translator .agents/skills (extensions_translate.rs:878) and Codex MCP config.toml; `ah agent models --agent codex` and `ah agent start --model` exist; docs/research/Tools/SessionFileExperiments/codex.py exists.
- OpenCode ACP host mitigation (acp_host.rs:100-133,460): agentInfo.name "OpenCode", <1.18.14 or non-plain version waited, 1 s quiet, capped by request_timeout, tests present.
- Extensions: OpenCode skills / mcp-servers facets Unverified (config_facet_records.rs:870,992), translator returns None (reported, not written).
- Credentials: `ah credentials import opencode` (credentials/import_opencode.rs), add refused (commands.rs:3340), retire suffix (custody.rs:59), placeholder ah-proxy-managed + 1-year lifetime (held_placeholder.rs:48,68), CODEX_CLIENT_ID (ah-credentials/src/held.rs:83), Q106 model forcing (start.rs:14748 remote_proxy_model).
- `held_login_remote_launch_e2e.rs` exists with the four `OPENCODE_DISABLE_*` vars and without DISABLE_DEFAULT_PLUGINS.
- Credential switching: just probe-agent-credential-switch-{versions,methods} recipes, agent-credential-switching/opencode.jsonl.
- opencode.py experiment tool; resume via --session (session_forker.rs); dev shell baseline pin 1.14.31 on x86_64-linux; opencode-local alias exists; OPENCODE_CONFIG_CONTENT used as top layer.
- Recording-Notes Known Limitations: AVX2 SIGILL and baseline build (opencode-baseline.nix) consistent.

### 3. Could not check

- Proxy header presentation (Bearer/x-api-key/x-goog-api-key), placeholder-refresh interception and Copilot routing (runtime, live accounts).
- Credential-switching measurement cells and the 1 s ACP quiet-window adequacy (needs live runs).
- Whether upstream OpenCode 1.14-1.19 still accepts `-q` / `-f json` (flag names in the mapping table are from 0.6.3).
- Upstream Codex/OpenCode/OpenHands behaviour claims (descriptive; not requirements on AH).
