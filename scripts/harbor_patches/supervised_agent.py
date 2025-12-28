#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Per-trial "true monitor loop" agent for Harbor evaluations.

This module is intentionally placed under `scripts/harbor_patches/` so it is
available on `PYTHONPATH` via `bin/harbor-patched` without modifying vendored
Harbor submodules.

The primary motivation is to implement the architecture described in
`specs/Public/Long-Horizon-Task-Execution.md` at the *per-trial* level:

- Supervisor loop:
  - Launch an implementation agent process (Codex) inside the task container.
  - Periodically run verifier-equivalent checks (when they are visible) and
    stop the implementor immediately on pass to avoid "cleanup-after-pass"
    regressions.
  - Detect stalls and terminate hung implementor sessions; capture diagnostics.
  - Optionally trigger a reviewer pass after repeated failures to provide
    guidance for the next revision.

Important constraint: Harbor's verifier tests are typically hidden from the
agent until after the agent exits. This supervisor therefore *only* uses
verifier-equivalent checks that are visible to the agent (e.g. `/app/test_outputs.py`).

Optionally, the supervisor can also run Harbor's *real* verifier between
revisions and only provide the implementor a sanitized pass/fail signal. This
approximates a "black-box verifier API" without exposing hidden tests.
"""

from __future__ import annotations

import asyncio
import base64
import json
import os
import shlex
import shutil
import textwrap
import time
from dataclasses import dataclass
from enum import Enum
from pathlib import Path

from harbor.agents.base import BaseAgent
from harbor.agents.installed.codex import Codex
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext
from harbor.models.trial.paths import EnvironmentPaths


@dataclass(frozen=True)
class _SupervisorConfig:
    max_revisions: int
    verify_interval_sec: int
    verify_timeout_sec: int
    stall_timeout_sec: int
    attempt_timeout_sec: int
    black_box_verifier: bool

    reviewer_after_failures: int
    reviewer_max_calls: int
    reviewer_model_name: str | None
    reviewer_reasoning_effort: str | None

    prompt_template_path: Path | None
    instruction_preamble: str


def _now_monotonic() -> float:
    return time.monotonic()


def _model_arg(model_name: str) -> str:
    # Harbor's `model_name` is often "provider/model"; Codex wants just the model.
    return model_name.split("/", maxsplit=1)[-1]


def _truncate(text: str, max_chars: int) -> str:
    if max_chars <= 0:
        return ""
    if len(text) <= max_chars:
        return text
    return text[: max_chars - 1] + "…"


class _VerifyStatus(str, Enum):
    PASS = "pass"
    FAIL = "fail"
    UNAVAILABLE = "unavailable"


@dataclass(frozen=True)
class _MonitorResult:
    passed: bool
    verify_available: bool


@dataclass(frozen=True)
class _BlackBoxVerifierResult:
    passed: bool
    reward: float | None
    output_dir: Path


class SupervisedCodexAgent(BaseAgent):
    """
    A Harbor agent that supervises Codex at the per-trial level.

    Configure via Harbor agent `import_path`:

      "agent": {
        "name": "codex-supervised",
        "import_path": "supervised_agent:SupervisedCodexAgent",
        "model_name": "gpt-5.1-codex",
        "kwargs": {
          "prompt_template_path": "bench/terminalbench/prompts/codex-ah/v29-terminalbench-minimal.md.j2",
          "max_revisions": 3,
          "attempt_timeout_sec": 7200,
          "stall_timeout_sec": 1200,
          "black_box_verifier": true,
          "verify_interval_sec": 120,
          "reviewer_model_name": "gpt-5.2",
          "reviewer_reasoning_effort": "xhigh"
        }
      }
    """

    def __init__(
        self,
        logs_dir: Path,
        model_name: str | None = None,
        logger=None,
        *,
        prompt_template_path: str | Path | None = None,
        instruction_preamble: str | None = None,
        max_revisions: int = 3,
        verify_interval_sec: int = 120,
        verify_timeout_sec: int = 600,
        stall_timeout_sec: int = 20 * 60,
        attempt_timeout_sec: int = 2 * 60 * 60,
        black_box_verifier: bool = False,
        reviewer_after_failures: int = 2,
        reviewer_max_calls: int = 1,
        reviewer_model_name: str | None = "gpt-5.2",
        reviewer_reasoning_effort: str | None = "xhigh",
        codex_version: str | None = None,
        **_ignored: object,
    ):
        super().__init__(logs_dir=logs_dir, model_name=model_name, logger=logger)

        self._codex_version = codex_version

        self._cfg = _SupervisorConfig(
            max_revisions=max(1, int(max_revisions)),
            verify_interval_sec=max(5, int(verify_interval_sec)),
            verify_timeout_sec=max(30, int(verify_timeout_sec)),
            stall_timeout_sec=max(60, int(stall_timeout_sec)),
            attempt_timeout_sec=max(60, int(attempt_timeout_sec)),
            black_box_verifier=bool(black_box_verifier),
            reviewer_after_failures=max(1, int(reviewer_after_failures)),
            reviewer_max_calls=max(0, int(reviewer_max_calls)),
            reviewer_model_name=reviewer_model_name,
            reviewer_reasoning_effort=reviewer_reasoning_effort,
            prompt_template_path=Path(prompt_template_path)
            if prompt_template_path
            else None,
            instruction_preamble=(instruction_preamble or "").strip(),
        )

        self._supervisor_dir = self.logs_dir / "supervisor"
        self._supervisor_dir.mkdir(parents=True, exist_ok=True)

    @staticmethod
    def name() -> str:
        return "codex-supervised"

    def version(self) -> str | None:
        return None

    async def setup(self, environment: BaseEnvironment) -> None:
        install_dir = self._supervisor_dir / "install-codex"
        install_dir.mkdir(parents=True, exist_ok=True)

        installer = Codex(
            logs_dir=install_dir,
            model_name=self.model_name,
            version=self._codex_version,
            logger=self.logger,
        )
        await installer.setup(environment=environment)

    async def run(
        self, instruction: str, environment: BaseEnvironment, context: AgentContext
    ) -> None:
        if not self.model_name:
            raise ValueError("SupervisedCodexAgent requires a model_name")

        openai_key = os.environ.get("OPENAI_API_KEY") or ""
        codex_auth_json_b64 = self._build_codex_auth_json_b64(openai_key=openai_key)

        # Write a lightweight, per-trial status file for debugging. This is not a
        # benchmark artifact; it's stored in the mounted logs directory.
        status_path = self._supervisor_dir / "trial.status.org"
        status_path.write_text(
            textwrap.dedent(
                f"""\
                #+TITLE: Harbor Trial Supervisor Status

                * Trial
                  :PROPERTIES:
                  :agent: {self.name()}
                  :model: {self.model_name}
                  :max_revisions: {self._cfg.max_revisions}
                  :black_box_verifier: {self._cfg.black_box_verifier}
                  :verify_interval_sec: {self._cfg.verify_interval_sec}
                  :stall_timeout_sec: {self._cfg.stall_timeout_sec}
                  :attempt_timeout_sec: {self._cfg.attempt_timeout_sec}
                  :END:

                * Attempts
                """
            )
        )

        task_instruction = instruction.strip() + "\n"

        reviewer_calls = 0
        consecutive_failures = 0
        reviewer_hint: str | None = None

        for attempt in range(1, self._cfg.max_revisions + 1):
            attempt_dir_host = self._supervisor_dir / f"attempt-{attempt:02d}"
            attempt_dir_host.mkdir(parents=True, exist_ok=True)
            attempt_dir_env = (
                EnvironmentPaths.agent_dir / "supervisor" / attempt_dir_host.name
            )

            attempt_instruction = self._compose_attempt_instruction(
                task_instruction,
                attempt=attempt,
                previous_failure_hint=reviewer_hint,
            )
            rendered_attempt_prompt = self._render_prompt(attempt_instruction)

            (attempt_dir_host / "instruction.txt").write_text(rendered_attempt_prompt)

            self._append_status_attempt(
                status_path,
                attempt=attempt,
                state="started",
                note=f"dir={attempt_dir_host.name}",
            )

            pid = await self._start_codex_background(
                environment=environment,
                attempt_dir_env=attempt_dir_env,
                attempt_dir_host=attempt_dir_host,
                openai_key=openai_key,
                codex_auth_json_b64=codex_auth_json_b64,
            )

            monitor = await self._monitor_until_done_or_pass(
                environment=environment,
                attempt_dir_host=attempt_dir_host,
                attempt_dir_env=attempt_dir_env,
                codex_pid=pid,
            )

            black_box_result: _BlackBoxVerifierResult | None = None
            if self._cfg.black_box_verifier:
                black_box_result = await self._run_black_box_verifier(
                    environment=environment,
                    attempt_dir_host=attempt_dir_host,
                    attempt=attempt,
                )
                if black_box_result.passed:
                    consecutive_failures = 0
                    self._append_status_attempt(
                        status_path,
                        attempt=attempt,
                        state="passed",
                        note="hidden verifier ok",
                    )
                    self._maybe_populate_usage_context(context, attempt_dir_host)
                    return
            else:
                if monitor.passed:
                    consecutive_failures = 0
                    self._append_status_attempt(
                        status_path,
                        attempt=attempt,
                        state="passed",
                        note="local verify ok",
                    )
                    self._maybe_populate_usage_context(context, attempt_dir_host)
                    return

                # If we cannot run verifier-equivalent checks (common when the verifier is
                # hidden), we cannot reliably do an inner "revise until pass" loop.
                # Return after the first attempt and let Harbor's verifier score it.
                if not monitor.verify_available:
                    self._append_status_attempt(
                        status_path,
                        attempt=attempt,
                        state="unverified",
                        note="no local verifier-equivalent check available; deferring to Harbor verifier",
                    )
                    self._maybe_populate_usage_context(context, attempt_dir_host)
                    return

            consecutive_failures += 1
            self._append_status_attempt(
                status_path,
                attempt=attempt,
                state="failed",
                note=f"verify failed (consecutive={consecutive_failures}, local_available={monitor.verify_available}, black_box={black_box_result is not None})",
            )

            failure_report = (attempt_dir_host / "verify-last.txt").read_text(
                errors="replace"
            )
            reviewer_hint = None

            if (
                self._cfg.reviewer_model_name
                and reviewer_calls < self._cfg.reviewer_max_calls
                and consecutive_failures >= self._cfg.reviewer_after_failures
                and monitor.verify_available
            ):
                reviewer_calls += 1
                reviewer_hint = await self._run_reviewer(
                    environment=environment,
                    openai_key=openai_key,
                    codex_auth_json_b64=codex_auth_json_b64,
                    base_instruction=task_instruction,
                    attempt_dir_host=attempt_dir_host,
                    failure_report=_truncate(failure_report, 8000),
                )

        # If we exhausted our revision budget, return without raising so Harbor still
        # runs the verifier and records the failure.
        self._maybe_populate_usage_context(context, self._last_attempt_dir())

    def _last_attempt_dir(self) -> Path:
        candidates = sorted(self._supervisor_dir.glob("attempt-*"))
        return candidates[-1] if candidates else self._supervisor_dir

    def _render_prompt(self, attempt_instruction: str) -> str:
        if not self._cfg.prompt_template_path:
            return attempt_instruction

        # Import locally to keep this module usable even if Harbor changes templating
        # internals.
        from harbor.utils.templating import render_prompt_template

        return render_prompt_template(self._cfg.prompt_template_path, attempt_instruction)

    def _compose_attempt_instruction(
        self,
        task_instruction: str,
        *,
        attempt: int,
        previous_failure_hint: str | None,
    ) -> str:
        parts: list[str] = []

        if self._cfg.instruction_preamble:
            parts.append(self._cfg.instruction_preamble)

        if attempt > 1:
            parts.append(
                textwrap.dedent(
                    f"""\
                    # SUPERVISOR CONTEXT

                    This is revision {attempt}. Fix the verifier-equivalent failures
                    recorded under `/logs/agent/supervisor/attempt-{attempt-1:02d}/verify-last.txt`.
                    """
                ).strip()
            )
            if self._cfg.black_box_verifier:
                parts.append(
                    textwrap.dedent(
                        f"""\
                        Hidden verifier summary (pass/fail only) is recorded under:
                        `/logs/agent/supervisor/attempt-{attempt-1:02d}/verify-black-box-summary.txt`.

                        Note: the supervisor does not provide hidden-test output. If the
                        hidden verifier fails but local checks pass, re-read the task
                        instruction and look for mismatches (paths, formats, exact strings).
                        """
                    ).strip()
                )

        if previous_failure_hint:
            parts.append(
                textwrap.dedent(
                    f"""\
                    # REVIEWER HINT (advice)

                    {previous_failure_hint}
                    """
                ).strip()
            )

        parts.append(task_instruction.strip())
        return "\n\n".join(parts).strip() + "\n"

    async def _start_codex_background(
        self,
        *,
        environment: BaseEnvironment,
        attempt_dir_env: Path,
        attempt_dir_host: Path,
        openai_key: str,
        codex_auth_json_b64: str,
    ) -> int:
        """
        Starts `codex exec` in the container in the background and returns its pid.

        We monitor progress via the mounted `codex.txt` output file; `CODEX_HOME`
        is only set when we are explicitly injecting credentials to avoid writing
        auth material into the mounted logs directory.
        """

        model = _model_arg(self.model_name or "")

        # NOTE: We write instruction.txt on the host; it is visible in-container via
        # the mounted logs directory.
        instruction_path_env = attempt_dir_env / "instruction.txt"
        output_path_env = attempt_dir_env / "codex.txt"

        codex_home_env = f"/tmp/ah-supervised-codex/{attempt_dir_host.name}"
        env = {"CODEX_HOME": codex_home_env, "CODEX_AUTH_JSON_B64": codex_auth_json_b64}
        if openai_key:
            env["OPENAI_API_KEY"] = openai_key

        # Keep auth material off the mounted logs directory to avoid persisting
        # secrets into `jobs/...`. We also unset the auth env vars before starting
        # Codex so they do not show up in `env` output.
        auth_setup = textwrap.dedent(
            """\
            mkdir -p "$CODEX_HOME"
            printf '%s' "$CODEX_AUTH_JSON_B64" | base64 -d >"$CODEX_HOME/auth.json"
            unset CODEX_AUTH_JSON_B64
            unset OPENAI_API_KEY || true
            """
        ).strip()

        # Use `setsid` to decouple the Codex process from the `docker compose exec`
        # session. We intentionally avoid killing the process group on "stop-on-pass"
        # to reduce the risk of terminating user-started background services.
        #
        # We also avoid shell-quoting huge instructions by piping from a file.
        command = textwrap.dedent(
            f"""\
            set -euo pipefail
            mkdir -p {shlex.quote(attempt_dir_env.as_posix())}
            mkdir -p {shlex.quote(codex_home_env)}

            {auth_setup if auth_setup else ":"}

            setsid codex exec \
              --dangerously-bypass-approvals-and-sandbox \
              --skip-git-repo-check \
              --model {shlex.quote(model)} \
              --json \
              -- - < {shlex.quote(instruction_path_env.as_posix())} \
              > {shlex.quote(output_path_env.as_posix())} 2>&1 &

            pid="$!"
            disown "$pid" || true
            echo "$pid"
            """
        ).strip()

        result = await environment.exec(command=command, cwd="/app", env=env)
        stdout = (result.stdout or "").strip()

        pid_str = stdout.splitlines()[-1].strip() if stdout else ""
        try:
            pid = int(pid_str)
        except ValueError as e:
            (attempt_dir_host / "start-failed.txt").write_text(stdout)
            raise RuntimeError(f"Failed to start Codex background process: {pid_str}") from e

        (attempt_dir_host / "pid.txt").write_text(f"{pid}\n")
        return pid

    async def _monitor_until_done_or_pass(
        self,
        *,
        environment: BaseEnvironment,
        attempt_dir_host: Path,
        attempt_dir_env: Path,
        codex_pid: int,
    ) -> _MonitorResult:
        """
        Returns whether verifier-equivalent checks passed (and we stop the implementor),
        and whether a verifier-equivalent check was available at all.
        """

        codex_log_host = attempt_dir_host / "codex.txt"

        last_progress = _now_monotonic()
        attempt_started = _now_monotonic()

        last_verify = 0.0
        last_size: int | None = None
        verify_available = False

        while True:
            if _now_monotonic() - attempt_started > self._cfg.attempt_timeout_sec:
                self._write_diag_bundle(attempt_dir_host, reason="attempt-timeout")
                await self._terminate_pid(environment, codex_pid, attempt_dir_env)
                status = await self._run_local_verify(environment, attempt_dir_host)
                verify_available = (
                    verify_available or status != _VerifyStatus.UNAVAILABLE
                )
                return _MonitorResult(passed=False, verify_available=verify_available)

            size = codex_log_host.stat().st_size if codex_log_host.exists() else None
            if size != last_size and size is not None:
                last_progress = _now_monotonic()
                last_size = size

            if _now_monotonic() - last_progress > self._cfg.stall_timeout_sec:
                self._write_diag_bundle(attempt_dir_host, reason="stall-timeout")
                await self._terminate_pid(environment, codex_pid, attempt_dir_env)
                status = await self._run_local_verify(environment, attempt_dir_host)
                verify_available = (
                    verify_available or status != _VerifyStatus.UNAVAILABLE
                )
                return _MonitorResult(passed=False, verify_available=verify_available)

            if _now_monotonic() - last_verify >= self._cfg.verify_interval_sec:
                last_verify = _now_monotonic()
                status = await self._run_local_verify(environment, attempt_dir_host)
                if status != _VerifyStatus.UNAVAILABLE:
                    verify_available = True
                if status == _VerifyStatus.PASS:
                    await self._stop_on_pass(environment, codex_pid, attempt_dir_env)
                    status2 = await self._run_local_verify(
                        environment, attempt_dir_host
                    )
                    verify_available = (
                        verify_available or status2 != _VerifyStatus.UNAVAILABLE
                    )
                    return _MonitorResult(
                        passed=status2 == _VerifyStatus.PASS,
                        verify_available=verify_available,
                    )

            if not await self._is_pid_running(environment, codex_pid):
                # Implementor ended. Run verify once more and return.
                status = await self._run_local_verify(environment, attempt_dir_host)
                verify_available = (
                    verify_available or status != _VerifyStatus.UNAVAILABLE
                )
                return _MonitorResult(
                    passed=status == _VerifyStatus.PASS,
                    verify_available=verify_available,
                )

            await asyncio.sleep(5)

    async def _is_pid_running(self, environment: BaseEnvironment, pid: int) -> bool:
        # Avoid `kill -0` because busybox shells can vary; `ps` is fine.
        result = await environment.exec(
            command=f"ps -p {pid} >/dev/null 2>&1; echo $?",
            cwd="/app",
            timeout_sec=30,
        )
        code = (result.stdout or "").strip().splitlines()[-1] if result.stdout else "1"
        return code == "0"

    async def _terminate_pid(
        self, environment: BaseEnvironment, pid: int, attempt_dir_env: Path
    ) -> None:
        # Best-effort termination for stalls/timeouts: try to kill the process group
        # first (if `setsid` made pid==pgid), then fall back to killing the pid.
        kill_log = attempt_dir_env / "supervisor-kill.txt"
        command = textwrap.dedent(
            f"""\
            set +e
            echo "TERM pgid=-{pid} @ $(date -Iseconds)" >> {shlex.quote(kill_log.as_posix())}
            kill -TERM -{pid} >/dev/null 2>&1 || true
            sleep 2
            kill -KILL -{pid} >/dev/null 2>&1 || true

            echo "TERM pid={pid} @ $(date -Iseconds)" >> {shlex.quote(kill_log.as_posix())}
            kill -TERM {pid} >/dev/null 2>&1 || true
            sleep 2
            kill -KILL {pid} >/dev/null 2>&1 || true

            rm -rf /tmp/ah-supervised-codex/{shlex.quote(attempt_dir_env.name)} >/dev/null 2>&1 || true
            """
        ).strip()
        await environment.exec(command=command, cwd="/app", timeout_sec=60)

    async def _stop_on_pass(
        self, environment: BaseEnvironment, pid: int, attempt_dir_env: Path
    ) -> None:
        """
        Stop the implementor immediately after a passing local verification.

        We terminate the pid (not the entire process group) to reduce the risk of
        killing background services required for subsequent verification.
        """
        kill_log = attempt_dir_env / "supervisor-stop-on-pass.txt"
        command = textwrap.dedent(
            f"""\
            set +e
            echo "TERM pid={pid} @ $(date -Iseconds)" >> {shlex.quote(kill_log.as_posix())}
            kill -TERM {pid} >/dev/null 2>&1 || true
            sleep 2
            kill -KILL {pid} >/dev/null 2>&1 || true

            rm -rf /tmp/ah-supervised-codex/{shlex.quote(attempt_dir_env.name)} >/dev/null 2>&1 || true
            """
        ).strip()
        await environment.exec(command=command, cwd="/app", timeout_sec=60)

    async def _run_local_verify(
        self, environment: BaseEnvironment, attempt_dir_host: Path
    ) -> _VerifyStatus:
        """
        Run a verifier-equivalent check if it is visible to the agent.

        For TerminalBench tasks, prefer `/tests/test_outputs.py` if it exists (rare;
        usually hidden) else `/app/test_outputs.py`.
        """

        verify_out = attempt_dir_host / "verify-last.txt"

        try:
            probe = await environment.exec(
                command=textwrap.dedent(
                    """\
                    set -euo pipefail
                    if [ -f /tests/test_outputs.py ]; then
                      echo /tests/test_outputs.py
                      exit 0
                    fi
                    if [ -f /app/test_outputs.py ]; then
                      echo /app/test_outputs.py
                      exit 0
                    fi
                    echo NONE
                    """
                ).strip(),
                cwd="/app",
                timeout_sec=30,
            )
            target = (
                (probe.stdout or "").strip().splitlines()[-1].strip()
                if probe.stdout
                else "NONE"
            )
            if target in ("", "NONE"):
                msg = "No verifier-equivalent test file found at /tests/test_outputs.py or /app/test_outputs.py"
                verify_out.write_text(msg + "\n")
                return _VerifyStatus.UNAVAILABLE

            result = await environment.exec(
                command=f"python -m pytest -q {shlex.quote(target)} -rA",
                cwd="/app",
                timeout_sec=self._cfg.verify_timeout_sec,
            )
            output = (result.stdout or "").strip()
            verify_out.write_text(output + ("\n" if output else ""))
            return _VerifyStatus.PASS if result.return_code == 0 else _VerifyStatus.FAIL
        except Exception as e:
            verify_out.write_text(f"verify invocation failed: {e}\n")
            return _VerifyStatus.FAIL

    async def _run_black_box_verifier(
        self,
        *,
        environment: BaseEnvironment,
        attempt_dir_host: Path,
        attempt: int,
    ) -> _BlackBoxVerifierResult:
        """
        Run Harbor's real verifier between revisions without leaking hidden tests.

        The supervisor uploads `/tests`, runs the task test script, and then wipes
        `/tests` and `/logs/verifier` before launching the next revision. Only a
        sanitized pass/fail summary is written into the mounted agent logs.
        """

        task_dir = environment.environment_dir.parent
        tests_dir = task_dir / "tests"
        test_path = tests_dir / "test.sh"

        summary_path = attempt_dir_host / "verify-black-box-summary.txt"

        hidden_root = environment.trial_paths.trial_dir / "supervisor_hidden"
        output_dir = hidden_root / "black-box-verifier" / f"attempt-{attempt:02d}"
        output_dir.mkdir(parents=True, exist_ok=True)

        def _write_summary(*, passed: bool) -> None:
            summary_path.write_text(
                f"black_box_verifier: {'PASS' if passed else 'FAIL'}\n"
            )

        reward: float | None = None
        passed = False

        try:
            if not tests_dir.is_dir() or not test_path.is_file():
                (output_dir / "error.txt").write_text(
                    f"missing tests_dir={tests_dir} or test_path={test_path}\n"
                )
                _write_summary(passed=False)
                return _BlackBoxVerifierResult(
                    passed=False, reward=None, output_dir=output_dir
                )

            # Best-effort cleanup in case this isn't the first verifier run.
            await environment.exec(
                command=textwrap.dedent(
                    """\
                    set +e
                    rm -rf /tests >/dev/null 2>&1 || true
                    rm -rf /logs/verifier/* /logs/verifier/.[!.]* /logs/verifier/..?* >/dev/null 2>&1 || true
                    """
                ).strip(),
                timeout_sec=120,
            )

            await environment.upload_dir(source_dir=tests_dir, target_dir="/tests")

            result = await environment.exec(
                command="bash /tests/test.sh",
                timeout_sec=self._cfg.verify_timeout_sec,
            )
            (output_dir / "stdout.txt").write_text((result.stdout or "") + "\n")
            if result.stderr:
                (output_dir / "stderr.txt").write_text(result.stderr + "\n")

            # Ensure verifier artifacts exist on host for parsing / snapshotting.
            if not environment.is_mounted:
                try:
                    await environment.download_dir(
                        source_dir=str(EnvironmentPaths.verifier_dir),
                        target_dir=environment.trial_paths.verifier_dir,
                    )
                except Exception as exc:
                    (output_dir / "download-verifier-dir-error.txt").write_text(
                        f"{exc}\n"
                    )

            reward_text = environment.trial_paths.reward_text_path
            reward_json = environment.trial_paths.reward_json_path

            if reward_text.exists():
                try:
                    reward = float(reward_text.read_text().strip())
                except Exception as exc:
                    (output_dir / "reward-parse-error.txt").write_text(f"{exc}\n")
                    reward = None
            elif reward_json.exists():
                try:
                    reward_data = json.loads(reward_json.read_text())
                    if isinstance(reward_data, dict) and "reward" in reward_data:
                        reward = float(reward_data["reward"])
                    else:
                        reward = None
                except Exception as exc:
                    (output_dir / "reward-parse-error.txt").write_text(f"{exc}\n")
                    reward = None
            else:
                reward = None

            passed = reward is not None and reward >= 1.0

            # Snapshot the mounted verifier dir (host-only) for debugging.
            verifier_dir = environment.trial_paths.verifier_dir
            if verifier_dir.exists():
                verifier_snapshot = output_dir / "verifier_dir"
                verifier_snapshot.mkdir(parents=True, exist_ok=True)
                for item in verifier_dir.iterdir():
                    try:
                        if item.is_dir():
                            shutil.copytree(
                                item,
                                verifier_snapshot / item.name,
                                dirs_exist_ok=True,
                            )
                        else:
                            shutil.copy2(item, verifier_snapshot / item.name)
                    except Exception:
                        continue

            _write_summary(passed=passed)
            return _BlackBoxVerifierResult(
                passed=passed, reward=reward, output_dir=output_dir
            )
        except Exception as exc:
            (output_dir / "exception.txt").write_text(f"{exc}\n")
            _write_summary(passed=False)
            return _BlackBoxVerifierResult(
                passed=False, reward=reward, output_dir=output_dir
            )
        finally:
            # Remove hidden tests + verifier outputs before the next revision so the
            # implementor cannot inspect them.
            try:
                await environment.exec(
                    command=textwrap.dedent(
                        """\
                        set +e
                        rm -rf /tests >/dev/null 2>&1 || true
                        rm -rf /logs/verifier/* /logs/verifier/.[!.]* /logs/verifier/..?* >/dev/null 2>&1 || true
                        """
                    ).strip(),
                    timeout_sec=120,
                )
            except Exception as exc:
                (output_dir / "cleanup-exception.txt").write_text(f"{exc}\n")

    async def _run_reviewer(
        self,
        *,
        environment: BaseEnvironment,
        openai_key: str,
        codex_auth_json_b64: str,
        base_instruction: str,
        attempt_dir_host: Path,
        failure_report: str,
    ) -> str | None:
        """
        Runs a read-only "reviewer" Codex call and returns a short hint string.

        The hint is meant to be injected into the next revision instruction.
        """

        if not self._cfg.reviewer_model_name:
            return None

        reviewer_dir_host = attempt_dir_host / "reviewer"
        reviewer_dir_host.mkdir(parents=True, exist_ok=True)

        reviewer_dir_env = (
            EnvironmentPaths.agent_dir
            / "supervisor"
            / attempt_dir_host.name
            / "reviewer"
        )

        review_prompt = textwrap.dedent(
            f"""\
            You are a reviewer for a TerminalBench-style task.

            Goal: provide concrete, minimal changes to make the verifier pass.
            Constraints:
            - Do NOT propose "cleanup after pass".
            - Be extremely literal about user-facing tokens (paths, proto fields, strings).
            - Suggest the smallest fix; include exact filenames and command lines.

            Task instruction (as given to the implementor):
            ---
            {base_instruction}
            ---

            Local verifier failure output (may be partial; treat as ground truth):
            ---
            {failure_report}
            ---

            Output format:
            - 3–8 bullets, each starting with a file path or command, describing what to change/run.
            """
        ).strip() + "\n"

        (reviewer_dir_host / "review-input.txt").write_text(review_prompt)

        codex_home_env = f"/tmp/ah-supervised-codex-reviewer/{attempt_dir_host.name}"
        env = {"CODEX_HOME": codex_home_env, "CODEX_AUTH_JSON_B64": codex_auth_json_b64}
        if openai_key:
            env["OPENAI_API_KEY"] = openai_key

        auth_setup = textwrap.dedent(
            """\
            mkdir -p "$CODEX_HOME"
            printf '%s' "$CODEX_AUTH_JSON_B64" | base64 -d >"$CODEX_HOME/auth.json"
            unset CODEX_AUTH_JSON_B64
            unset OPENAI_API_KEY || true
            """
        ).strip()

        auth_cleanup = textwrap.dedent(
            f"""\
            rm -rf "$CODEX_HOME/auth.json" || true
            rm -rf {shlex.quote(codex_home_env)} || true
            """
        ).strip()

        model = _model_arg(self._cfg.reviewer_model_name)
        reasoning_effort = self._cfg.reviewer_reasoning_effort
        reasoning_flag = (
            f"--config {shlex.quote(f'model_reasoning_effort=\"{reasoning_effort}\"')}"
            if reasoning_effort
            else ""
        )

        out_path_env = reviewer_dir_env / "reviewer.txt"
        command = textwrap.dedent(
            f"""\
            set -euo pipefail
            mkdir -p {shlex.quote(reviewer_dir_env.as_posix())}
            mkdir -p {shlex.quote(codex_home_env)}

            {auth_setup if auth_setup else ":"}

            codex -a never -s read-only exec \
              --skip-git-repo-check \
              --model {shlex.quote(model)} \
              {reasoning_flag} \
              --json \
              -- - < {shlex.quote((reviewer_dir_env / "review-input.txt").as_posix())} \
              > {shlex.quote(out_path_env.as_posix())} 2>&1 || true

            {auth_cleanup if auth_cleanup else ":"}
            """
        ).strip()

        await environment.exec(command=command, cwd="/app", env=env, timeout_sec=1800)

        reviewer_out = reviewer_dir_host / "reviewer.txt"
        if not reviewer_out.exists():
            return None

        # Attempt to extract the last assistant message from the Codex JSON output.
        try:
            hint = self._extract_last_text_from_codex_jsonl(reviewer_out.read_text())
        except Exception:
            hint = reviewer_out.read_text(errors="replace")

        hint = hint.strip()
        return _truncate(hint, 4000) if hint else None

    @staticmethod
    def _extract_last_text_from_codex_jsonl(raw: str) -> str:
        """
        Best-effort extraction of the last assistant message text from Codex JSONL.

        Falls back to the raw string if parsing fails.
        """
        last_text: str | None = None
        for line in raw.splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                parsed = json.loads(line)
            except json.JSONDecodeError:
                continue
            if not isinstance(parsed, dict):
                continue
            content = parsed.get("content")
            if isinstance(content, list):
                # This mirrors Harbor's Codex agent extraction logic.
                parts = []
                for block in content:
                    if isinstance(block, dict) and isinstance(block.get("text"), str):
                        parts.append(block["text"])
                if parts:
                    last_text = "".join(parts)
            elif isinstance(parsed.get("output"), str):
                last_text = parsed["output"]
        return last_text if last_text is not None else raw

    def _write_diag_bundle(self, attempt_dir_host: Path, *, reason: str) -> None:
        diag_dir = attempt_dir_host / "diagnostics"
        diag_dir.mkdir(parents=True, exist_ok=True)

        (diag_dir / "reason.txt").write_text(f"{reason}\n")

        codex_log = attempt_dir_host / "codex.txt"
        if codex_log.exists():
            (diag_dir / "codex-tail.txt").write_text(
                "\n".join(codex_log.read_text(errors="replace").splitlines()[-200:])
                + "\n"
            )

        pid_path = attempt_dir_host / "pid.txt"
        if pid_path.exists():
            (diag_dir / "pid.txt").write_text(pid_path.read_text(errors="replace"))

    def _append_status_attempt(
        self, status_path: Path, *, attempt: int, state: str, note: str
    ) -> None:
        with status_path.open("a", encoding="utf-8") as f:
            f.write(f"\n** Attempt {attempt:02d}\n")
            f.write(f"   - state: {state}\n")
            f.write(f"   - note: {note}\n")

    def _maybe_populate_usage_context(
        self, context: AgentContext, attempt_dir_host: Path
    ) -> None:
        """
        Populate Harbor token usage from Codex JSON logs (best-effort).
        """

        codex_log = attempt_dir_host / "codex.txt"
        if not codex_log.exists():
            return

        # Reuse Harbor's Codex usage parsing by pointing a Codex instance at our
        # attempt directory.
        try:
            parser = Codex(
                logs_dir=attempt_dir_host,
                model_name=self.model_name,
                logger=self.logger,
            )
            parser.populate_context_post_run(context)
        except Exception:
            return

    def _build_codex_auth_json_b64(self, *, openai_key: str) -> str:
        """
        Mirror Harbor's Codex auth propagation into the container.

        Harbor's built-in Codex agent base64-encodes the host auth JSON and writes
        it to `$CODEX_HOME/auth.json` inside the container. This supports both API
        keys and the token-based auth produced by `codex login`.
        """

        auth_path = Path(
            os.environ.get("CODEX_AUTH_FILE", Path.home() / ".codex" / "auth.json")
        )

        auth_json: str | None = None
        if auth_path.is_file():
            try:
                auth_json = auth_path.read_text()
            except OSError as exc:
                if self.logger:
                    self.logger.warning(f"Failed to read Codex auth file {auth_path}: {exc}")

        if auth_json:
            try:
                auth_json_obj = json.loads(auth_json)
                auth_json = json.dumps(
                    auth_json_obj, ensure_ascii=False, separators=(",", ":")
                )
            except json.JSONDecodeError as exc:
                if self.logger:
                    self.logger.warning(
                        f"Failed to parse Codex auth file as JSON {auth_path}: {exc}"
                    )
                auth_json = None

        if not auth_json:
            auth_json = json.dumps(
                {"OPENAI_API_KEY": openai_key},
                ensure_ascii=False,
                separators=(",", ":"),
            )

        return base64.b64encode(auth_json.encode("utf-8")).decode("ascii")
