# Gemini CLI 0.68.0 — hook capture observations

Recorded 2026-12-04 on a Linux workstation. **Real `gemini` binary, scripted
model**: `GOOGLE_GEMINI_BASE_URL` pointed at Agent Harbor's scenario mock
(`llm-api-proxy test-server --agent-type gemini`), with
`security.auth.selectedType = "gemini-api-key"` and a dummy `GEMINI_API_KEY`.
The operator is not logged in to Gemini CLI on this host (no
`~/.gemini/oauth_creds.json`, no auth in settings, no API key), so the real
model was not available. The mock asked for `echo ah-deny-me` and `echo hi`
in one response; Gemini ran both `BeforeTool` hooks concurrently.

## Setup that worked

- `GEMINI_CLI_HOME=<tmp>/home`; hooks in `<tmp>/home/.gemini/settings.json`
  (`registration.settings.json`): `hooks.<Event>[{matcher?, hooks:[{type:"command", name, command}]}]`.
- `GEMINI_CLI_TRUST_WORKSPACE=true` (what Agent Harbor sets for
  non-interactive launches). Gemini treats settings hooks as unavailable in an
  untrusted folder (`hookRegistry.ts`); this run did not test the untrusted case.
- `gemini -p "<prompt>" --yolo -o stream-json </dev/null`.
- Set `TMPDIR`: on an error Gemini writes `gemini-client-error-*.json` into
  `os.tmpdir()` (an earlier attempt wrote one into `/tmp`; it was deleted).

## Events observed

`SessionStart` (`source: "startup"`), `BeforeAgent` (carries `prompt`),
`PreCompress` (`trigger: "auto"`, fired twice in this two-request session),
`BeforeToolSelection` (carries the whole `llm_request`) x2, `BeforeTool` x2,
`AfterTool` (allowed call only; `tool_response.llmContent` wraps the output in
`<untrusted_context>`), `AfterAgent` (`prompt`, `prompt_response`,
`stop_hook_active`), `SessionEnd` (`reason: "exit"`).
Registered but not fired: `Notification`. `BeforeModel` was not registered.

Tool name is native: `run_shell_command`. Every payload has `timestamp`;
there is no `tool_use_id`/call id in `BeforeTool`/`AfterTool`.

## Exit 2 on BeforeTool

- The tool did **not** run.
- stream-json `tool_result`: `status: "error"`, `error.type: "policy_violation"`,
  `output`/`error.message`: `Tool execution blocked: <stderr>`.
- The model received the call's function response as
  `{"error": "Tool execution blocked: <stderr>"}` (as logged by the mock).
- stderr: `Hook(s) [cap-BeforeTool] failed for event BeforeTool...` warnings;
  the session continued and exited 0.

## Hook environment

`GEMINI_PROJECT_DIR`, `CLAUDE_PROJECT_DIR`, `GEMINI_CWD`, `GEMINI_SESSION_ID`,
`GEMINI_PLANS_DIR`, `GEMINI_CLI_HOME`, and the agent's `GEMINI_API_KEY`.
