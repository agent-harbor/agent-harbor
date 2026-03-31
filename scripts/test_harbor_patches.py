#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

import importlib.util
import py_compile
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock


REPO_ROOT = Path(__file__).resolve().parent.parent


def _load_supervised_agent_module():
    harbor = types.ModuleType("harbor")
    agents = types.ModuleType("harbor.agents")
    agents_base = types.ModuleType("harbor.agents.base")
    agents_installed = types.ModuleType("harbor.agents.installed")
    agents_codex = types.ModuleType("harbor.agents.installed.codex")
    environments = types.ModuleType("harbor.environments")
    environments_base = types.ModuleType("harbor.environments.base")
    models = types.ModuleType("harbor.models")
    models_agent = types.ModuleType("harbor.models.agent")
    models_agent_context = types.ModuleType("harbor.models.agent.context")
    models_trial = types.ModuleType("harbor.models.trial")
    models_trial_paths = types.ModuleType("harbor.models.trial.paths")

    class DummyBaseAgent:
        def __init__(self, logs_dir=None, model_name=None, logger=None, *args, **kwargs):
            self.logs_dir = logs_dir
            self.model_name = model_name
            self.logger = logger

    class DummyCodex(DummyBaseAgent):
        def populate_context_post_run(self, context):
            return None

    class DummyBaseEnvironment:
        pass

    class DummyAgentContext:
        pass

    class DummyEnvironmentPaths:
        agent_dir = Path("/logs/agent")

    agents_base.BaseAgent = DummyBaseAgent
    agents_codex.Codex = DummyCodex
    environments_base.BaseEnvironment = DummyBaseEnvironment
    models_agent_context.AgentContext = DummyAgentContext
    models_trial_paths.EnvironmentPaths = DummyEnvironmentPaths

    stubs = {
        "harbor": harbor,
        "harbor.agents": agents,
        "harbor.agents.base": agents_base,
        "harbor.agents.installed": agents_installed,
        "harbor.agents.installed.codex": agents_codex,
        "harbor.environments": environments,
        "harbor.environments.base": environments_base,
        "harbor.models": models,
        "harbor.models.agent": models_agent,
        "harbor.models.agent.context": models_agent_context,
        "harbor.models.trial": models_trial,
        "harbor.models.trial.paths": models_trial_paths,
    }
    sys.modules.update(stubs)

    spec = importlib.util.spec_from_file_location(
        "test_supervised_agent_module",
        REPO_ROOT / "scripts" / "harbor_patches" / "supervised_agent.py",
    )
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


class HarborPatchesTest(unittest.IsolatedAsyncioTestCase):
    def test_supervised_agent_patch_compiles(self) -> None:
        py_compile.compile(
            str(REPO_ROOT / "scripts" / "harbor_patches" / "supervised_agent.py"),
            doraise=True,
        )
        py_compile.compile(
            str(REPO_ROOT / "scripts" / "harbor_patches" / "sitecustomize.py"),
            doraise=True,
        )

    def test_harbor_wrapper_prefers_evals_venv(self) -> None:
        wrapper = (REPO_ROOT / "bin" / "harbor-patched").read_text()
        self.assertIn('.venv-evals/harbor/bin/harbor', wrapper)
        self.assertIn("just evals-install-harbor", wrapper)

    def test_extract_contract_handles_instruction_paths_and_formats(self) -> None:
        module = _load_supervised_agent_module()
        instruction = (
            "I have a database in WAL mode in /app/. "
            "Create a JSON file in /app/recovered.json and expose it on port 8080."
        )
        contract = module._extract_contract(instruction)
        self.assertIn("/app", contract["paths"])
        self.assertIn("/app/recovered.json", contract["paths"])
        self.assertIn("json", contract["format_tokens"])
        self.assertIn(8080, contract["ports"])
        self.assertNotIn("/app/. ", contract["paths"])

    def test_extract_contract_captures_relative_file_mentions(self) -> None:
        module = _load_supervised_agent_module()
        instruction = (
            "Ensure that main.tex compiles with no overfull hbox warnings. "
            "You may only replace words in input.tex with synonyms from synonyms.txt."
        )
        contract = module._extract_contract(instruction)
        self.assertIn("main.tex", contract["paths"])
        self.assertIn("input.tex", contract["paths"])
        self.assertIn("synonyms.txt", contract["paths"])
        self.assertIn("tex", contract["format_tokens"])
        self.assertIn("txt", contract["format_tokens"])

    def test_extract_contract_captures_coq_source_mentions(self) -> None:
        module = _load_supervised_agent_module()
        instruction = (
            "Fix the incomplete proof in plus_comm.v and compile it with coqc."
        )
        contract = module._extract_contract(instruction)
        self.assertIn("plus_comm.v", contract["paths"])
        self.assertIn("v", contract["format_tokens"])

    def test_count_completed_command_executions_ignores_non_command_events(self) -> None:
        module = _load_supervised_agent_module()
        log_text = "\n".join(
            [
                '{"type":"thread.started"}',
                '{"type":"item.completed","item":{"type":"reasoning","text":"noop"}}',
                '{"type":"item.completed","item":{"type":"command_execution","command":"pwd"}}',
                '{"type":"item.started","item":{"type":"command_execution","command":"ls"}}',
                '{"type":"item.completed","item":{"type":"command_execution","command":"rg foo"}}',
            ]
        )
        self.assertEqual(2, module._count_completed_command_executions(log_text))

    def test_initial_brief_validator_rejects_meta_progress_reply(self) -> None:
        module = _load_supervised_agent_module()
        self.assertFalse(
            module._looks_like_complete_initial_brief(
                "I’m checking the database files directly so the brief can be concrete."
            )
        )
        self.assertTrue(
            module._looks_like_complete_initial_brief(
                """
                ## Technical Approach
                - Inspect the WAL header and decrypt/repair it without rewriting the base DB.

                ## Dependencies And Constraints
                - Keep `/app/main.db` unchanged.
                - Output `/app/recovered.json`.

                ## Risks And Failure Modes
                - A repaired WAL can still be unreadable if the header bytes stay invalid.

                ## Verification Plan
                - Confirm SQLite sees 11 rows.
                - Compare the JSON output against the SQL query result.

                ## Planning Notes
                - Recover the WAL first, then export JSON sorted by id.
                """
            )
        )

    def test_initial_brief_validator_rejects_leading_meta_before_heading(self) -> None:
        module = _load_supervised_agent_module()
        self.assertFalse(
            module._looks_like_complete_initial_brief(
                """
                I am updating the research plan and will return the result shortly.
                citations

                1. Technical Approach
                - Do the work.

                2. Dependencies And Constraints
                - Respect constraints.

                3. Risks And Failure Modes
                - Wrong log path.

                4. Verification Plan
                - Run pdflatex.

                5. Planning Notes
                - Keep it simple.
                """
            )
        )

    def test_initial_local_verify_preamble_summarizes_probe_state(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            agent = module.SupervisedCodexAgent(
                logs_dir=Path(tmpdir) / "logs",
                model_name="gpt-5.2",
            )
            agent._task_contract = {
                "paths": ["main.tex", "input.tex", "synonyms.txt"],
                "ports": [],
                "format_tokens": ["tex", "txt"],
            }
            attempt_dir = Path(tmpdir) / "logs" / "supervisor" / "attempt-01"
            attempt_dir.mkdir(parents=True, exist_ok=True)
            (attempt_dir / "verify-last.txt").write_text(
                "\n".join(
                    [
                        "task: overfull-hbox",
                        "local_probes:",
                        "- [PASS] protected files unchanged (main.tex, synonyms.txt)",
                        "- [FAIL] pdflatex compiles with no Overfull \\\\hbox warnings",
                        "local_verify: FAIL",
                    ]
                )
                + "\n"
            )

            preamble = agent._initial_local_verify_preamble(
                attempt_dir_host=attempt_dir
            )

            self.assertIsNotNone(preamble)
            assert preamble is not None
            self.assertIn("# INITIAL LOCAL PROBES (starting state)", preamble)
            self.assertIn("attempt-01/verify-last.txt", preamble)
            self.assertIn("protected-file probe already passed", preamble)
            self.assertIn("Protected contract files already passed: `main.tex`, `synonyms.txt`", preamble)
            self.assertIn("Editable contract files to work on first: `input.tex`.", preamble)
            self.assertIn("Only one likely editable contract file remains: `input.tex`.", preamble)
            self.assertIn("- [FAIL] pdflatex compiles with no Overfull", preamble)
            self.assertIn("- overall local_verify=FAIL", preamble)
            self.assertNotIn("task: overfull-hbox", preamble)

    def test_compose_attempt_instruction_includes_initial_probe_summary(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            agent = module.SupervisedCodexAgent(
                logs_dir=Path(tmpdir) / "logs",
                model_name="gpt-5.2",
                instruction_preamble="Supervisor preamble.",
            )

            instruction = agent._compose_attempt_instruction(
                "Solve the task.",
                attempt=1,
                initial_local_verify="# INITIAL LOCAL PROBES (starting state)\n- [FAIL] sample probe",
                previous_failure_hint=None,
                self_brief=None,
                external_brief=None,
            )

            self.assertIn("Supervisor preamble.", instruction)
            self.assertIn("# INITIAL LOCAL PROBES (starting state)", instruction)
            self.assertIn("- [FAIL] sample probe", instruction)
            self.assertTrue(instruction.rstrip().endswith("Solve the task."))

    def test_compose_attempt_instruction_includes_stuck_file_directive(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            tmpdir_path = Path(tmpdir)
            agent = module.SupervisedCodexAgent(
                logs_dir=tmpdir_path / "logs",
                model_name="gpt-5.2",
            )
            summary_path = (
                tmpdir_path
                / "logs"
                / "supervisor"
                / "attempt-01"
                / "attempt_summary.json"
            )
            summary_path.parent.mkdir(parents=True, exist_ok=True)
            summary_path.write_text(
                '{"monitor":{"termination_reason":"single-editable-file-no-edit:/app/input.tex"}}\n'
            )

            instruction = agent._compose_attempt_instruction(
                "Solve the task.",
                attempt=2,
                initial_local_verify=None,
                previous_failure_hint=None,
                self_brief=None,
                external_brief=None,
            )

            self.assertIn("# EXECUTION DIRECTIVE", instruction)
            self.assertIn("never changed `/app/input.tex`", instruction)
            self.assertIn("make a concrete edit to `/app/input.tex`", instruction)

    async def test_prepare_single_editable_guard_uses_protected_probe_state(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            tmpdir_path = Path(tmpdir)
            agent = module.SupervisedCodexAgent(
                logs_dir=tmpdir_path / "logs",
                model_name="gpt-5.2",
            )
            agent._task_contract = {
                "paths": ["main.tex", "input.tex", "synonyms.txt"],
                "ports": [],
                "format_tokens": ["tex", "txt"],
            }
            verify_last = tmpdir_path / "verify-last.txt"
            verify_last.write_text(
                "- [PASS] protected files unchanged (main.tex, synonyms.txt)\n"
            )

            class DummyEnvironment:
                async def exec(self, command, cwd=None, env=None, timeout_sec=None, user=None):
                    if "for candidate in" in command:
                        return types.SimpleNamespace(
                            stdout="/app/input.tex\n", stderr="", return_code=0
                        )
                    if "sha256_file" in command:
                        return types.SimpleNamespace(
                            stdout="baseline-hash\n", stderr="", return_code=0
                        )
                    raise AssertionError(command)

            guard = await agent._prepare_single_editable_guard(
                DummyEnvironment(),
                verify_last_host=verify_last,
            )

            self.assertIsNotNone(guard)
            assert guard is not None
            self.assertEqual("/app/input.tex", guard.path_env)
            self.assertEqual("baseline-hash", guard.baseline_hash)

    async def test_single_editable_guard_reason_triggers_after_readonly_spin(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            tmpdir_path = Path(tmpdir)
            agent = module.SupervisedCodexAgent(
                logs_dir=tmpdir_path / "logs",
                model_name="gpt-5.2",
            )
            codex_log = tmpdir_path / "codex.txt"
            codex_log.write_text(
                "\n".join(
                    [
                        '{"type":"item.completed","item":{"type":"command_execution","command":"pwd"}}',
                        '{"type":"item.completed","item":{"type":"command_execution","command":"ls"}}',
                        '{"type":"item.completed","item":{"type":"command_execution","command":"sed"}}',
                        '{"type":"item.completed","item":{"type":"command_execution","command":"rg"}}',
                        '{"type":"item.completed","item":{"type":"command_execution","command":"rg again"}}',
                    ]
                )
                + "\n"
            )

            class DummyEnvironment:
                async def exec(self, command, cwd=None, env=None, timeout_sec=None, user=None):
                    return types.SimpleNamespace(
                        stdout="same-hash\n", stderr="", return_code=0
                    )

            guard = module._SingleEditableGuard(
                path_env="/app/input.tex",
                baseline_hash="same-hash",
            )
            with mock.patch.object(module, "_now_monotonic", return_value=100.0):
                reason = await agent._single_editable_guard_reason(
                    DummyEnvironment(),
                    guard=guard,
                    codex_log_host=codex_log,
                    attempt_started=0.0,
                )

            self.assertEqual("single-editable-file-no-edit:/app/input.tex", reason)


class HarborAhAskPromptTest(unittest.IsolatedAsyncioTestCase):
    async def test_initial_brief_prompt_includes_self_research_and_uses_research(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            agent = module.SupervisedCodexAgent(
                logs_dir=Path(tmpdir) / "logs",
                model_name="gpt-5.4",
                ah_ask_browser_profile="chatgpt-pro",
                ah_ask_service="chatgpt",
                ah_ask_binary="/tmp/ah",
            )
            agent._task_name_for_verify = "build-pov-ray"
            agent._task_contract = {
                "paths": ["/app/deps/illum1.pov", "/usr/local/bin/povray"],
                "ports": [],
                "format_tokens": ["pov"],
            }
            agent._supervisor_dir = Path(tmpdir) / "supervisor"
            expected = (
                "## Specialized Domain Knowledge\n"
                "- POV-Ray 2.2 needs the include path set explicitly at runtime.\n\n"
                "## Most Likely Solution Paths\n"
                "- 1. Build the renderer first, then validate includes.\n\n"
                "## Spec And Test Improvements\n"
                "- Treat `/usr/local/bin/povray` as the deliverable.\n\n"
                "## Implementation Guidance\n"
                "- Build the tree before validating the renderer.\n\n"
                "## Failure Patterns And Blind Spots\n"
                "- Missing include paths will look like runtime failures.\n\n"
                "## What Not To Assume\n"
                "- ChatGPT Pro cannot inspect the extracted source tree.\n"
            )

            with mock.patch.object(agent, "_run_ah_ask_prompt", return_value=expected) as run_prompt:
                result = await agent._maybe_run_ah_ask_initial_brief(
                    task_instruction="Build POV-Ray 2.2 and render /app/deps/illum1.pov.",
                    self_brief=(
                        "## Current Task Understanding\n"
                        "- Need a working renderer binary.\n"
                    ),
                )

            self.assertEqual(expected, result)
            self.assertEqual("research", run_prompt.await_args.kwargs["subcommand"])
            prompt = run_prompt.await_args.kwargs["prompt"]
            self.assertIn("## Local Agent Context And Draft Plan", prompt)
            self.assertIn("## Current Task Understanding", prompt)
            self.assertIn("## Output Requirements", prompt)
            self.assertIn("Specialized Domain Knowledge", prompt)
            self.assertIn("Most Likely Solution Paths", prompt)
            self.assertIn("Rank the solution paths from most likely to less likely", prompt)

    async def test_invalid_initial_brief_sequence_returns_none(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            agent = module.SupervisedCodexAgent(
                logs_dir=Path(tmpdir) / "logs",
                model_name="gpt-5.2",
                ah_ask_browser_profile="chatgpt-pro",
                ah_ask_service="chatgpt",
                ah_ask_binary="/tmp/ah",
            )
            agent._task_name_for_verify = "db-wal-recovery"
            agent._task_contract = {
                "paths": ["/app", "/app/recovered.json"],
                "ports": [],
                "format_tokens": ["json", "sqlite"],
            }
            agent._supervisor_dir = Path(tmpdir) / "supervisor"

            with mock.patch.object(
                agent,
                "_run_ah_ask_prompt",
                side_effect=[
                    "I’m checking the database files under /app first.",
                    "Working on the recovery and the deliverable now.",
                ],
            ) as run_prompt:
                result = await agent._maybe_run_ah_ask_initial_brief(
                    task_instruction="Recover the WAL and write /app/recovered.json.",
                    self_brief="## Current Task Understanding\n- Recover the WAL safely.\n",
                )

            self.assertIsNone(result)
            self.assertEqual(2, run_prompt.await_count)
            self.assertEqual("research", run_prompt.await_args_list[0].kwargs["subcommand"])
            self.assertEqual("research", run_prompt.await_args_list[1].kwargs["subcommand"])

    async def test_run_self_research_brief_sources_nvm_before_invoking_codex(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            tmpdir_path = Path(tmpdir)
            out_dir_host = tmpdir_path / "logs" / "supervisor" / "self-research"

            agent = module.SupervisedCodexAgent(
                logs_dir=tmpdir_path / "logs",
                model_name="gpt-5.4",
                ah_ask_browser_profile="chatgpt-pro",
                ah_ask_service="chatgpt",
                ah_ask_binary="/tmp/ah",
            )
            agent._task_name_for_verify = "db-wal-recovery"
            agent._task_contract = {
                "paths": ["/app/main.db", "/app/recovered.json"],
                "ports": [],
                "format_tokens": ["json", "sqlite"],
            }
            agent._supervisor_dir = tmpdir_path / "logs" / "supervisor"

            captured: dict[str, object] = {}

            class DummyEnvironment:
                async def exec(self, command, cwd=None, env=None, timeout_sec=None, user=None):
                    captured["command"] = command
                    captured["env"] = env
                    out_dir_host.mkdir(parents=True, exist_ok=True)
                    (out_dir_host / "self-research.txt").write_text(
                        '{"output":"## Current Task Understanding\\n- Recover rows from the WAL.\\n\\n## Local Spec And Probe Plan\\n- Compare JSON to SQLite output.\\n\\n## Execution Sketch\\n- Repair the WAL before exporting JSON.\\n\\n## Unknowns To Resolve Locally\\n- Determine whether the WAL header is corrupt.\\n"}\n'
                    )
                    return types.SimpleNamespace(stdout="", stderr="", return_code=0)

            brief = await agent._run_self_research_brief(
                environment=DummyEnvironment(),
                openai_key="",
                codex_auth_json_b64="e30=",
                task_instruction="Recover the WAL and write /app/recovered.json.",
            )

            self.assertIsNotNone(brief)
            assert brief is not None
            self.assertIn("## Current Task Understanding", brief)
            command = captured["command"]
            self.assertIn('export NVM_DIR="${NVM_DIR:-$HOME/.nvm}"', command)
            self.assertIn('. "$NVM_DIR/nvm.sh"', command)
            self.assertIn('command -v codex >/dev/null 2>&1', command)
            self.assertIn("codex -a never -s read-only exec", command)

    async def test_run_ah_ask_prompt_uses_prompt_file_and_records_failure_metadata(
        self,
    ) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            tmpdir_path = Path(tmpdir)
            logs_dir = Path(tmpdir) / "logs"
            agent = module.SupervisedCodexAgent(
                logs_dir=logs_dir,
                model_name="gpt-5.2",
                ah_ask_browser_profile="chatgpt-pro",
                ah_ask_service="chatgpt",
                ah_ask_binary="/tmp/ah",
                ah_ask_chromium_path="/tmp/chrome",
                ah_ask_timeout_sec=45,
            )

            captured: dict[str, object] = {}

            class DummyProc:
                returncode = 1

                async def communicate(self):
                    return b"", b""

            async def fake_create_subprocess_exec(*args, **kwargs):
                captured["args"] = args
                captured["env"] = kwargs.get("env")
                return DummyProc()

            with mock.patch.object(
                module.asyncio, "create_subprocess_exec", side_effect=fake_create_subprocess_exec
            ):
                result = await agent._run_ah_ask_prompt(
                    prompt="example prompt",
                    output_dir_host=tmpdir_path / "ah-ask",
                    stem="unit-test",
                )

            self.assertIsNone(result)
            args = captured["args"]
            self.assertIn("--no-stream", args)
            self.assertIn("--prompt-file", args)
            self.assertNotIn("example prompt", args)
            prompt_index = args.index("--prompt-file") + 1
            prompt_path = Path(args[prompt_index])
            self.assertTrue(prompt_path.exists())
            self.assertEqual("example prompt", prompt_path.read_text())
            self.assertEqual("/tmp/chrome", captured["env"]["AH_CHROMIUM_PATH"])

            stderr_text = (tmpdir_path / "ah-ask" / "unit-test-stderr.txt").read_text()
            self.assertIn("returncode: 1", stderr_text)
            self.assertIn("stdout_empty: True", stderr_text)
            self.assertIn("stderr_empty: True", stderr_text)

    async def test_run_ah_ask_prompt_accepts_research_subcommand(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            tmpdir_path = Path(tmpdir)
            agent = module.SupervisedCodexAgent(
                logs_dir=tmpdir_path / "logs",
                model_name="gpt-5.2",
                ah_ask_browser_profile="chatgpt-pro",
                ah_ask_service="chatgpt",
                ah_ask_binary="/tmp/ah",
            )

            captured: dict[str, object] = {}

            class DummyProc:
                returncode = 1

                async def communicate(self):
                    return b"", b""

            async def fake_create_subprocess_exec(*args, **kwargs):
                captured["args"] = args
                return DummyProc()

            with mock.patch.object(
                module.asyncio, "create_subprocess_exec", side_effect=fake_create_subprocess_exec
            ):
                result = await agent._run_ah_ask_prompt(
                    prompt="example prompt",
                    output_dir_host=tmpdir_path / "ah-research",
                    stem="unit-test-research",
                    subcommand="research",
                )

            self.assertIsNone(result)
            args = captured["args"]
            self.assertEqual("/tmp/ah", args[0])
            self.assertEqual("research", args[1])

    async def test_start_codex_background_sources_nvm_before_invoking_codex(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            tmpdir_path = Path(tmpdir)
            attempt_dir_host = tmpdir_path / "logs" / "supervisor" / "attempt-01"
            attempt_dir_host.mkdir(parents=True, exist_ok=True)

            agent = module.SupervisedCodexAgent(
                logs_dir=tmpdir_path / "logs",
                model_name="gpt-5.2",
            )

            captured: dict[str, object] = {}

            class DummyEnvironment:
                async def exec(self, command, cwd=None, env=None, timeout_sec=None, user=None):
                    captured["command"] = command
                    captured["env"] = env
                    return types.SimpleNamespace(stdout="4321\n", stderr="", return_code=0)

            pid = await agent._start_codex_background(
                environment=DummyEnvironment(),
                attempt_dir_env=module.EnvironmentPaths.agent_dir / "supervisor" / "attempt-01",
                attempt_dir_host=attempt_dir_host,
                openai_key="",
                codex_auth_json_b64="e30=",
            )

            self.assertEqual(4321, pid)
            command = captured["command"]
            self.assertIn('export NVM_DIR="${NVM_DIR:-$HOME/.nvm}"', command)
            self.assertIn('. "$NVM_DIR/nvm.sh"', command)
            self.assertIn('command -v codex >/dev/null 2>&1', command)
            self.assertIn("setsid codex exec", command)

    async def test_run_reviewer_sources_nvm_before_invoking_codex(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            tmpdir_path = Path(tmpdir)
            attempt_dir_host = tmpdir_path / "logs" / "supervisor" / "attempt-01"
            attempt_dir_host.mkdir(parents=True, exist_ok=True)
            reviewer_out = attempt_dir_host / "reviewer" / "reviewer.txt"

            agent = module.SupervisedCodexAgent(
                logs_dir=tmpdir_path / "logs",
                model_name="gpt-5.2",
                reviewer_model_name="gpt-5.2",
            )

            captured: dict[str, object] = {}

            class DummyEnvironment:
                async def exec(self, command, cwd=None, env=None, timeout_sec=None, user=None):
                    captured["command"] = command
                    reviewer_out.parent.mkdir(parents=True, exist_ok=True)
                    reviewer_out.write_text("- /app/input.tex: shorten a synonym\n")
                    return types.SimpleNamespace(stdout="", stderr="", return_code=0)

            hint = await agent._run_reviewer(
                environment=DummyEnvironment(),
                openai_key="",
                codex_auth_json_b64="e30=",
                base_instruction="Fix the task.",
                attempt_dir_host=attempt_dir_host,
                failure_report="probe failed",
            )

            self.assertEqual("- /app/input.tex: shorten a synonym", hint)
            command = captured["command"]
            self.assertIn('export NVM_DIR="${NVM_DIR:-$HOME/.nvm}"', command)
            self.assertIn('. "$NVM_DIR/nvm.sh"', command)
            self.assertIn('command -v codex >/dev/null 2>&1', command)
            self.assertIn("codex -a never -s read-only exec", command)

    async def test_setup_prefers_supervised_fallback_before_stock_installer(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            logs_dir = Path(tmpdir) / "logs"
            agent = module.SupervisedCodexAgent(
                logs_dir=logs_dir,
                model_name="gpt-5.2",
            )

            class DummyInstaller:
                def __init__(self, *args, **kwargs):
                    raise AssertionError("stock Harbor installer should not run")

                async def setup(self, environment):
                    raise AssertionError("unreachable")

            calls: list[tuple[str | None, str]] = []

            class DummyEnvironment:
                async def exec(self, command, cwd=None, env=None, timeout_sec=None, user=None):
                    calls.append((user, command))
                    if "codex --version" in command and "npm install -g" not in command:
                        return types.SimpleNamespace(
                            stdout="",
                            stderr="codex not found",
                            return_code=127,
                        )
                    return types.SimpleNamespace(
                        stdout="codex-cli 0.117.0\n",
                        stderr="",
                        return_code=0,
                    )

            with mock.patch.object(module, "Codex", DummyInstaller):
                await agent.setup(DummyEnvironment())

            install_dir = logs_dir / "supervisor" / "install-codex"
            self.assertTrue((install_dir / "fallback-used.txt").exists())
            self.assertFalse((install_dir / "fallback-trigger.txt").exists())
            combined = "\n\n".join(command for _, command in calls)
            self.assertIn("npm bin -g", combined)
            self.assertIn("command -v codex >/dev/null 2>&1 ||", combined)
            self.assertIn('ln -sf "$BIN_PATH" "/usr/local/bin/$bin"', combined)

    async def test_local_verify_wraps_python3_probes_with_python_fallback(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            tmpdir_path = Path(tmpdir)
            agent = module.SupervisedCodexAgent(
                logs_dir=tmpdir_path / "logs",
                model_name="gpt-5.2",
            )
            agent._local_probe_plan = [
                module._Probe(name="python probe", command="python3 - <<'PY'\nprint('ok')\nPY")
            ]
            agent._task_name_for_verify = "unit-test"

            captured: dict[str, object] = {}

            class DummyEnvironment:
                async def exec(self, command, cwd=None, env=None, timeout_sec=None, user=None):
                    captured["command"] = command
                    return types.SimpleNamespace(stdout="ok\n", stderr="", return_code=0)

            status = await agent._run_local_verify(
                DummyEnvironment(),
                tmpdir_path / "logs" / "supervisor" / "attempt-01",
                module.EnvironmentPaths.agent_dir / "supervisor" / "attempt-01",
            )

            self.assertEqual(module._VerifyStatus.PASS, status)
            self.assertIn('python3() { python "$@"; }', captured["command"])

    async def test_capture_sha256_baseline_uses_shell_hashing(self) -> None:
        module = _load_supervised_agent_module()

        with tempfile.TemporaryDirectory() as tmpdir:
            agent = module.SupervisedCodexAgent(
                logs_dir=Path(tmpdir) / "logs",
                model_name="gpt-5.2",
            )

            captured: dict[str, object] = {}

            class DummyEnvironment:
                async def exec(self, command, cwd=None, env=None, timeout_sec=None, user=None):
                    captured["command"] = command
                    return types.SimpleNamespace(
                        stdout="/app/main.tex\tabc\n/app/synonyms.txt\tdef\n",
                        stderr="",
                        return_code=0,
                    )

            baseline = await agent._capture_sha256_baseline(
                DummyEnvironment(),
                paths=["/app/main.tex", "/app/synonyms.txt"],
            )

            self.assertEqual(
                {
                    "/app/main.tex": "abc",
                    "/app/synonyms.txt": "def",
                },
                baseline,
            )
            self.assertIn("sha256_file()", captured["command"])
            self.assertNotIn("python3 - <<'PY'", captured["command"])

    def test_overfull_hbox_protected_files_probe_is_shell_only(self) -> None:
        module = _load_supervised_agent_module()
        agent = module.SupervisedCodexAgent(
            logs_dir=Path("/tmp/logs"),
            model_name="gpt-5.2",
        )
        probes = agent._probe_plan_overfull_hbox(
            baseline={
                "/app/main.tex": "abc",
                "/app/synonyms.txt": "def",
            }
        )
        self.assertEqual(2, len(probes))
        self.assertNotIn("python3", probes[0].command)
        self.assertIn("sha256sum", probes[0].command)

    def test_prove_plus_comm_probe_runs_coqc(self) -> None:
        module = _load_supervised_agent_module()
        agent = module.SupervisedCodexAgent(
            logs_dir=Path("/tmp/logs"),
            model_name="gpt-5.2",
        )
        probes = agent._probe_plan_prove_plus_comm()
        self.assertEqual(1, len(probes))
        self.assertTrue(probes[0].required)
        self.assertIn("cd /workspace", probes[0].command)
        self.assertIn("coqc plus_comm.v", probes[0].command)
        self.assertIn("test -f plus_comm.vo", probes[0].command)


if __name__ == "__main__":
    unittest.main()
