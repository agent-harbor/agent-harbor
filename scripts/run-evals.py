#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
AI Agent Benchmark Evaluation Runner

This script runs AI coding agent benchmarks (SWE-bench, Terminal-Bench, Commit0, etc.)
using Agent Harbor's sandboxed execution environment.

The script supports:
- Multiple benchmark suites: swe-bench, terminal-bench, commit0, swe-bench-pro
- Multiple agent types: claude, codex, goose, opencode, etc.
- Model selection for supported agents
- Running specific tests or full benchmark suites
- Integration with Agent Harbor's `ah task` and `ah agent start` commands

USAGE EXAMPLES:

  # List available benchmarks
  %(prog)s --list-benchmarks

  # List available tests for a benchmark
  %(prog)s --benchmark swe-bench --list-tests

  # Run SWE-bench with Claude agent (default model)
  %(prog)s --benchmark swe-bench --agent claude

  # Run specific SWE-bench test with Codex
  %(prog)s --benchmark swe-bench --test sympy__sympy-20590 --agent codex

  # Run Terminal-Bench with custom model
  %(prog)s --benchmark terminal-bench --agent claude --model claude-sonnet-4-5

  # Run in dry-run mode to see commands
  %(prog)s --benchmark swe-bench --agent claude --dry-run

  # Run with Agent Harbor task (creates branch, tracks progress)
  %(prog)s --benchmark swe-bench --test django__django-16379 --agent claude --use-ah-task
"""

import argparse
import json
import logging
import os
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Dict, List, Optional

# Add scripts directory to path for test_utils
script_dir = Path(__file__).parent
sys.path.insert(0, str(script_dir))

from test_utils import (
    cargo_target_dir,
    find_project_root,
    find_zfs_mount_point,
    print_command_info,
    print_dry_run_header,
    setup_script_logging,
)


# =============================================================================
# Benchmark Configuration
# =============================================================================

@dataclass
class BenchmarkConfig:
    """Configuration for a benchmark suite."""
    name: str
    display_name: str
    vendor_path: str  # Relative to vendor/evals/
    install_cmd: List[str]  # pip install command
    description: str
    supported_agents: List[str] = field(default_factory=list)
    default_agent: str = "claude"
    # Command to list available tests
    list_tests_cmd: Optional[List[str]] = None
    # Function to generate the evaluation command
    eval_cmd_generator: Optional[str] = None


BENCHMARKS: Dict[str, BenchmarkConfig] = {
    "swe-bench": BenchmarkConfig(
        name="swe-bench",
        display_name="SWE-bench",
        vendor_path="swe-bench",
        install_cmd=["pip", "install", "-e", "."],
        description="Princeton's benchmark for resolving real GitHub issues",
        supported_agents=["claude", "codex", "goose", "opencode", "gemini"],
        default_agent="claude",
    ),
    "swe-bench-verified": BenchmarkConfig(
        name="swe-bench-verified",
        display_name="SWE-bench Verified",
        vendor_path="swe-bench",
        install_cmd=["pip", "install", "-e", "."],
        description="Human-validated subset of SWE-bench (500 tasks)",
        supported_agents=["claude", "codex", "goose", "opencode", "gemini"],
        default_agent="claude",
    ),
    "terminal-bench": BenchmarkConfig(
        name="terminal-bench",
        display_name="Terminal-Bench",
        vendor_path="terminal-bench",
        install_cmd=["pip", "install", "-e", "."],
        description="Stanford's benchmark for CLI agent tasks",
        supported_agents=["claude", "codex", "goose", "opencode"],
        default_agent="claude",
    ),
    "commit0": BenchmarkConfig(
        name="commit0",
        display_name="Commit0",
        vendor_path="commit0",
        install_cmd=["pip", "install", "-e", "."],
        description="Library generation from scratch benchmark",
        supported_agents=["claude", "codex", "goose", "opencode"],
        default_agent="claude",
    ),
    "swe-bench-pro": BenchmarkConfig(
        name="swe-bench-pro",
        display_name="SWE-bench Pro",
        vendor_path="swe-bench-pro",
        install_cmd=["pip", "install", "-e", "."],
        description="Scale AI's long-horizon benchmark (107+ lines, 4+ files)",
        supported_agents=["claude", "codex", "goose", "opencode", "gemini"],
        default_agent="claude",
    ),
    "harbor": BenchmarkConfig(
        name="harbor",
        display_name="Harbor Framework",
        vendor_path="harbor",
        install_cmd=["pip", "install", "-e", "."],
        description="Terminal-Bench execution harness (for reference)",
        supported_agents=["claude", "codex"],
        default_agent="claude",
    ),
}

# Agent to model mapping (defaults)
# Default models for each agent
# See: https://platform.claude.com/docs/en/about-claude/models/overview
# Using aliases (e.g., claude-sonnet-4-5) which point to the latest snapshot
AGENT_DEFAULT_MODELS: Dict[str, str] = {
    "claude": "claude-sonnet-4-5",  # Alias for claude-sonnet-4-5-20250929
    "codex": "gpt-4.1",
    "goose": "claude-sonnet-4-5",
    "opencode": "anthropic/claude-sonnet-4-5",
    "gemini": "gemini-2.5-pro",
}


# =============================================================================
# Helper Functions
# =============================================================================

def run_command(
    cmd: List[str],
    cwd: Optional[Path] = None,
    check: bool = True,
    capture_output: bool = False,
    timeout: Optional[int] = None,
    show_output: bool = True,
    inherit_tty: bool = False,
) -> subprocess.CompletedProcess:
    """
    Run a command with logging.

    Args:
        cmd: Command and arguments as a list
        cwd: Working directory for the command
        check: Raise exception on non-zero exit code
        capture_output: Capture stdout/stderr instead of showing
        timeout: Timeout in seconds
        show_output: Whether to show command output (ignored if capture_output=True)
        inherit_tty: If True, explicitly inherit stdin/stdout/stderr for TTY passthrough.
                     Use this for interactive commands that need real-time output.

    Returns:
        CompletedProcess instance
    """
    cmd_str = " ".join(str(c) for c in cmd)
    if cwd:
        logging.info(f"$ cd {cwd} && {cmd_str}")
    else:
        logging.info(f"$ {cmd_str}")

    # Flush output streams before running command to ensure logs appear before command output
    sys.stdout.flush()
    sys.stderr.flush()

    if inherit_tty and not capture_output:
        # Explicitly inherit TTY for real-time output streaming
        # This ensures the subprocess output appears immediately without buffering
        return subprocess.run(
            cmd,
            cwd=cwd,
            check=check,
            timeout=timeout,
            stdin=sys.stdin,
            stdout=sys.stdout,
            stderr=sys.stderr,
        )
    else:
        return subprocess.run(
            cmd,
            cwd=cwd,
            check=check,
            capture_output=capture_output,
            timeout=timeout,
        )


def get_vendor_evals_dir() -> Path:
    """Get the vendor/evals directory path."""
    project_root = find_project_root()
    return project_root / "vendor" / "evals"


def get_benchmark_path(benchmark: BenchmarkConfig) -> Path:
    """Get the full path to a benchmark's vendor directory."""
    return get_vendor_evals_dir() / benchmark.vendor_path


def check_benchmark_installed(benchmark: BenchmarkConfig) -> bool:
    """Check if a benchmark is installed (submodule initialized)."""
    benchmark_path = get_benchmark_path(benchmark)
    # Check if directory exists and has content (not empty submodule)
    return benchmark_path.exists() and any(benchmark_path.iterdir())


def install_benchmark(benchmark: BenchmarkConfig, dry_run: bool = False) -> bool:
    """Install a benchmark package using pip."""
    benchmark_path = get_benchmark_path(benchmark)

    if not check_benchmark_installed(benchmark):
        logging.error(
            f"Benchmark {benchmark.name} not found at {benchmark_path}. "
            "Run 'git submodule update --init' first."
        )
        return False

    install_cmd = benchmark.install_cmd.copy()
    # Replace '.' with actual path
    install_cmd = [benchmark_path if arg == "." else arg for arg in install_cmd]

    if dry_run:
        print(f"Would run: {' '.join(str(c) for c in install_cmd)}")
        return True

    logging.info(f"Installing {benchmark.display_name}...")
    try:
        subprocess.run(
            [str(c) for c in install_cmd],
            check=True,
            cwd=benchmark_path,
        )
        logging.info(f"Successfully installed {benchmark.display_name}")
        return True
    except subprocess.CalledProcessError as e:
        logging.error(f"Failed to install {benchmark.display_name}: {e}")
        return False


def list_benchmarks():
    """List all available benchmarks."""
    print("\nAvailable Benchmarks:")
    print("=" * 60)
    for name, config in BENCHMARKS.items():
        installed = "✓" if check_benchmark_installed(config) else "✗"
        print(f"  [{installed}] {name:20} - {config.description}")
    print()
    print("Legend: [✓] installed, [✗] not installed")
    print("\nTo install all benchmarks: just evals-install-deps")


def list_swe_bench_tests(benchmark: str, filter_repo: Optional[str] = None, limit: int = 50) -> int:
    """List available test IDs from SWE-bench datasets."""
    try:
        from datasets import load_dataset
    except ImportError:
        logging.error("datasets package not installed. Run: just evals-install-deps")
        return 1

    # Map benchmark name to HuggingFace dataset
    dataset_map = {
        "swe-bench": "princeton-nlp/SWE-bench",
        "swe-bench-verified": "princeton-nlp/SWE-bench_Verified",
        "swe-bench-pro": "princeton-nlp/SWE-bench_Pro",  # May not exist yet
    }

    dataset_name = dataset_map.get(benchmark)
    if not dataset_name:
        logging.error(f"No dataset mapping for benchmark: {benchmark}")
        return 1

    print(f"\nLoading {benchmark} test instances from {dataset_name}...")
    try:
        ds = load_dataset(dataset_name, split="test")
    except Exception as e:
        logging.error(f"Failed to load dataset: {e}")
        return 1

    # Collect and optionally filter instances
    instances = []
    repos = set()
    for item in ds:
        instance_id = item["instance_id"]
        repo = instance_id.rsplit("-", 1)[0].replace("__", "/")
        repos.add(repo)
        if filter_repo is None or filter_repo.lower() in instance_id.lower():
            instances.append(instance_id)

    print(f"\nTotal instances: {len(ds)}")
    print(f"Unique repositories: {len(repos)}")

    if filter_repo:
        print(f"Filtered by '{filter_repo}': {len(instances)} matches")

    print(f"\n{'Instance ID':<50} Repository")
    print("-" * 70)

    for instance_id in instances[:limit]:
        repo = instance_id.rsplit("-", 1)[0].replace("__", "/")
        print(f"{instance_id:<50} {repo}")

    if len(instances) > limit:
        print(f"\n... and {len(instances) - limit} more (use --filter to narrow results)")

    # Show available repos for reference
    print(f"\nAvailable repositories ({len(repos)} total):")
    sorted_repos = sorted(repos)
    for repo in sorted_repos[:20]:
        print(f"  {repo}")
    if len(sorted_repos) > 20:
        print(f"  ... and {len(sorted_repos) - 20} more")

    print(f"\nTip: Use --filter <keyword> to search for specific tests")
    print(f"Example: just evals-list-tests swe-bench --filter django")

    return 0


def create_eval_working_dir(
    benchmark_name: str,
    test_name: Optional[str] = None,
) -> Path:
    """Create a working directory for the evaluation run."""
    # Try ZFS first for CoW snapshots
    zfs_mount = find_zfs_mount_point()
    if zfs_mount:
        base_dir = zfs_mount / "evals"
    else:
        project_root = find_project_root()
        base_dir = project_root / "eval-runs"

    # Create timestamped directory
    timestamp = datetime.now(timezone.utc).strftime("%Y%m%d-%H%M%S")
    test_suffix = f"-{test_name}" if test_name else ""
    run_dir = base_dir / f"{benchmark_name}{test_suffix}-{timestamp}"
    run_dir.mkdir(parents=True, exist_ok=True)

    return run_dir


def setup_swe_bench_task(
    test_id: str,
    working_dir: Path,
    dataset: str = "princeton-nlp/SWE-bench_Verified",
) -> Dict:
    """Set up a SWE-bench task by loading instance data from HuggingFace."""
    try:
        from datasets import load_dataset
    except ImportError:
        logging.error("datasets package not installed. Run: pip install datasets")
        sys.exit(1)

    logging.info(f"Loading SWE-bench instance {test_id} from {dataset}...")

    # Load the dataset
    ds = load_dataset(dataset, split="test")

    # Find the specific instance
    instance = None
    for item in ds:
        if item["instance_id"] == test_id:
            instance = item
            break

    if not instance:
        logging.error(f"Instance {test_id} not found in {dataset}")
        sys.exit(1)

    # Clone the repository at the specified commit
    repo_dir = working_dir / "repo"
    repo_url = f"https://github.com/{instance['repo']}.git"
    base_commit = instance["base_commit"]

    logging.info(f"Cloning {instance['repo']} at commit {base_commit}...")

    # Use a blobless clone for faster downloads while supporting any commit
    # --filter=blob:none downloads tree/commit objects immediately but fetches blobs on demand
    run_command(
        ["git", "clone", "--filter=blob:none", repo_url, str(repo_dir)],
        capture_output=True,
    )
    run_command(
        ["git", "checkout", base_commit],
        cwd=repo_dir,
        capture_output=True,
    )

    # Save instance metadata
    metadata_path = working_dir / "instance.json"
    with open(metadata_path, "w") as f:
        json.dump(
            {
                "instance_id": instance["instance_id"],
                "repo": instance["repo"],
                "base_commit": base_commit,
                "problem_statement": instance["problem_statement"],
                "hints_text": instance.get("hints_text", ""),
            },
            f,
            indent=2,
        )

    return {
        "repo_dir": repo_dir,
        "instance": instance,
        "metadata_path": metadata_path,
        "dataset": dataset,
    }


def build_ah_command(
    args: argparse.Namespace,
    repo_dir: Path,
    prompt: str,
    working_dir: Path,
) -> List[str]:
    """Build the ah command for running the agent."""
    project_root = find_project_root()
    binary_dir = "release" if args.release else "debug"
    ah_name = "ah.exe" if sys.platform == "win32" else "ah"
    ah_binary = cargo_target_dir(project_root) / binary_dir / ah_name

    if args.use_ah_task:
        # Use ah task for full task management (branches, tracking)
        cmd = [
            str(ah_binary),
            "task",
            "--prompt", prompt,
            "--agent", args.agent,
            "--repo", str(repo_dir),
            "--sandbox", args.sandbox,
            "--yes",  # Non-interactive
        ]
        if args.model:
            cmd.extend(["--model", args.model])
    else:
        # Use ah agent start for direct agent execution
        cmd = [
            str(ah_binary),
            "agent",
            "start",
            "--agent", args.agent,
            "--cwd", str(repo_dir),
            "--non-interactive",
            "--fs-snapshots", args.fs_snapshots,
            "--working-copy", args.working_copy,
            "--prompt", prompt,
        ]
        if args.model:
            cmd.extend(["--model", args.model])

    return cmd


def run_swe_bench_eval(args: argparse.Namespace) -> int:
    """Run a SWE-bench evaluation."""
    if not args.test:
        logging.error("SWE-bench requires --test <instance_id>")
        print("\nExample instance IDs:")
        print("  sympy__sympy-20590")
        print("  django__django-16379")
        print("  requests__requests-5171")
        return 1

    # Create working directory
    working_dir = create_eval_working_dir("swe-bench", args.test)
    logging.info(f"Working directory: {working_dir}")

    # Setup the task (clone repo, load instance)
    task_info = setup_swe_bench_task(
        args.test,
        working_dir,
        dataset="princeton-nlp/SWE-bench_Verified" if "verified" in args.benchmark else "princeton-nlp/SWE-bench",
    )

    # Build the prompt from the problem statement
    instance = task_info["instance"]
    prompt = f"""Fix the following GitHub issue in this repository:

## Issue: {instance['instance_id']}

{instance['problem_statement']}

{instance.get('hints_text', '')}

Please analyze the codebase, identify the root cause, and submit a fix.
"""

    # Build and run the ah command
    cmd = build_ah_command(args, task_info["repo_dir"], prompt, working_dir)

    if args.dry_run:
        print_dry_run_header()
        print_command_info(
            "Agent Harbor Command",
            " ".join(cmd),
            working_dir=str(task_info["repo_dir"]),
        )
        return 0

    # Use inherit_tty=True so the agent's output streams to the terminal in real-time
    result = run_command(cmd, cwd=task_info["repo_dir"], check=False, inherit_tty=True)

    # After agent completes, collect the patch
    patch_path = working_dir / "agent_patch.diff"
    try:
        diff_result = run_command(
            ["git", "diff", "HEAD"],
            cwd=task_info["repo_dir"],
            capture_output=True,
            check=False,
        )
        if diff_result.stdout:
            patch_path.write_text(diff_result.stdout.decode() if isinstance(diff_result.stdout, bytes) else diff_result.stdout)
            logging.info(f"Patch saved to: {patch_path}")
    except Exception as e:
        logging.warning(f"Failed to collect patch: {e}")

    # Run verification if not skipped and patch was generated
    if not args.skip_verify and patch_path.exists():
        verify_result = run_swe_bench_verification(
            instance_id=args.test,
            patch_content=patch_path.read_text(),
            working_dir=working_dir,
            model_name=args.model or AGENT_DEFAULT_MODELS.get(args.agent, "unknown"),
            dataset=task_info["dataset"],
            timeout=args.verify_timeout,
        )
        return verify_result
    elif not patch_path.exists():
        logging.warning("No patch was generated - skipping verification")
    else:
        logging.info("Verification skipped (--skip-verify flag)")
        logging.info(f"Patch saved to: {patch_path}")

    return result.returncode


def run_swe_bench_verification(
    instance_id: str,
    patch_content: str,
    working_dir: Path,
    model_name: str,
    dataset: str = "princeton-nlp/SWE-bench",
    max_workers: int = 1,
    timeout: int = 1800,
) -> int:
    """
    Run SWE-bench verification harness to check if the patch fixes the issue.

    This uses Docker to create an isolated environment, apply the patch,
    and run the test suite to verify the fix.

    Args:
        instance_id: The SWE-bench instance ID (e.g., sympy__sympy-13480)
        patch_content: The diff/patch content generated by the agent
        working_dir: Directory for evaluation artifacts
        model_name: Name of the model (for logging/organization)
        dataset: HuggingFace dataset name
        max_workers: Number of parallel workers for evaluation
        timeout: Timeout in seconds for running tests

    Returns:
        0 if the patch passes verification, 1 otherwise
    """
    logging.info("=" * 60)
    logging.info("Running SWE-bench verification...")
    logging.info("=" * 60)

    # Check if Docker is available
    try:
        run_command(["docker", "info"], capture_output=True)
    except (subprocess.CalledProcessError, FileNotFoundError):
        logging.error(
            "Docker is not available. SWE-bench verification requires Docker.\n"
            "Install Docker: https://docs.docker.com/engine/install/"
        )
        return 1

    # Create predictions file in SWE-bench format
    predictions_path = working_dir / "predictions.json"
    predictions = [
        {
            "instance_id": instance_id,
            "model_name_or_path": model_name.replace("/", "__"),
            "model_patch": patch_content,
        }
    ]
    with open(predictions_path, "w") as f:
        json.dump(predictions, f, indent=2)
    logging.info(f"Predictions saved to: {predictions_path}")

    # Prepare run ID
    run_id = f"eval-{instance_id}-{datetime.now(timezone.utc).strftime('%Y%m%d-%H%M%S')}"

    # Build the evaluation command
    eval_cmd = [
        sys.executable,
        "-m", "swebench.harness.run_evaluation",
        "--dataset_name", dataset,
        "--predictions_path", str(predictions_path),
        "--instance_ids", instance_id,
        "--max_workers", str(max_workers),
        "--timeout", str(timeout),
        "--run_id", run_id,
        "--report_dir", str(working_dir),
    ]

    # On ARM systems (macOS M-series), use local builds instead of pulling from DockerHub
    import platform
    if platform.machine() in ("arm64", "aarch64"):
        eval_cmd.extend(["--namespace", ""])

    # Run the evaluation with TTY inheritance for real-time Docker/test output
    try:
        result = run_command(
            eval_cmd,
            cwd=working_dir,
            timeout=timeout + 300,  # Add buffer for Docker operations
            check=False,
            inherit_tty=True,
        )
    except subprocess.TimeoutExpired:
        logging.error(f"Evaluation timed out after {timeout + 300} seconds")
        return 1

    # Parse and report results
    # SWE-bench outputs reports as: <model_name>.<run_id>.json in the report directory
    report_pattern = f"*.{run_id}.json"
    report_files = list(working_dir.glob(report_pattern))

    if report_files:
        report_path = report_files[0]  # Take the first matching file
        logging.info(f"Found report: {report_path}")

        try:
            with open(report_path) as f:
                results = json.load(f)

            logging.info("")
            logging.info("=" * 60)
            logging.info("VERIFICATION RESULTS")
            logging.info("=" * 60)

            # SWE-bench v2 schema uses resolved_ids/unresolved_ids
            resolved = results.get("resolved_ids", [])
            unresolved = results.get("unresolved_ids", [])
            error_ids = results.get("error_ids", [])

            # Log summary stats
            logging.info(f"Total instances: {results.get('total_instances', 0)}")
            logging.info(f"Resolved: {results.get('resolved_instances', 0)}")
            logging.info(f"Unresolved: {results.get('unresolved_instances', 0)}")
            logging.info(f"Errors: {results.get('error_instances', 0)}")

            if instance_id in resolved:
                logging.info(f"✅ PASSED: {instance_id} - Patch resolves the issue!")
                print(f"\n✅ VERIFICATION PASSED: {instance_id}")
                print(f"   The agent's patch successfully fixes the issue.")
                return 0
            elif instance_id in unresolved:
                logging.info(f"❌ FAILED: {instance_id} - Patch does not resolve the issue")
                print(f"\n❌ VERIFICATION FAILED: {instance_id}")
                print(f"   The agent's patch does not fix the issue or causes test failures.")

                # Try to find more details in the logs
                log_dir = working_dir / "logs" / "run_evaluation" / run_id
                if log_dir.exists():
                    print(f"   Check logs at: {log_dir}")
                return 1
            elif instance_id in error_ids:
                logging.info(f"⚠️ ERROR: {instance_id} - Evaluation encountered an error")
                print(f"\n⚠️ VERIFICATION ERROR: {instance_id}")
                print(f"   The evaluation encountered an error. Check logs for details.")
                log_dir = working_dir / "logs" / "run_evaluation" / run_id
                if log_dir.exists():
                    print(f"   Check logs at: {log_dir}")
                return 1
            else:
                logging.warning(f"Instance {instance_id} not found in results")
                return 1

        except Exception as e:
            logging.error(f"Failed to parse results: {e}")
            return 1
    else:
        logging.warning(f"Results file not found matching pattern: {report_pattern}")
        logging.warning(f"Directory contents: {list(working_dir.iterdir())}")

    return result.returncode


def run_terminal_bench_eval(args: argparse.Namespace) -> int:
    """Run a Terminal-Bench evaluation."""
    # Terminal-Bench uses its own CLI (tb) for evaluation
    # We'll use ah agent start to run the agent within the benchmark's Docker environment

    working_dir = create_eval_working_dir("terminal-bench", args.test)
    logging.info(f"Working directory: {working_dir}")

    # Build Terminal-Bench command
    tb_cmd = ["tb", "run"]

    if args.test:
        tb_cmd.extend(["--task", args.test])

    # Map agent to Terminal-Bench agent name
    agent_map = {
        "claude": "terminus",  # Terminal-Bench's default agent
        "codex": "codex",
    }
    tb_agent = agent_map.get(args.agent, "terminus")
    tb_cmd.extend(["--agent", tb_agent])

    # Add model
    model = args.model or AGENT_DEFAULT_MODELS.get(args.agent, "claude-sonnet-4-5")
    tb_cmd.extend(["--model", f"anthropic/{model}" if "claude" in model else model])

    if args.dry_run:
        print_dry_run_header()
        print_command_info(
            "Terminal-Bench Command",
            " ".join(tb_cmd),
            working_dir=str(working_dir),
        )
        return 0

    logging.info(f"Running Terminal-Bench: {' '.join(tb_cmd)}")
    result = subprocess.run(tb_cmd, cwd=working_dir)

    return result.returncode


def run_commit0_eval(args: argparse.Namespace) -> int:
    """Run a Commit0 evaluation."""
    working_dir = create_eval_working_dir("commit0", args.test)
    logging.info(f"Working directory: {working_dir}")

    # Commit0 uses its own CLI
    if args.test:
        # Run specific library
        cmd = ["commit0", "evaluate", "--repo", args.test]
    else:
        # Run full benchmark setup first
        cmd = ["commit0", "setup"]

    if args.dry_run:
        print_dry_run_header()
        print_command_info(
            "Commit0 Command",
            " ".join(cmd),
            working_dir=str(working_dir),
        )
        return 0

    logging.info(f"Running Commit0: {' '.join(cmd)}")
    result = subprocess.run(cmd, cwd=working_dir)

    return result.returncode


def run_benchmark(args: argparse.Namespace) -> int:
    """Run the specified benchmark."""
    benchmark = BENCHMARKS.get(args.benchmark)
    if not benchmark:
        logging.error(f"Unknown benchmark: {args.benchmark}")
        list_benchmarks()
        return 1

    # Check agent is supported
    if args.agent not in benchmark.supported_agents:
        logging.error(
            f"Agent '{args.agent}' not supported for {benchmark.display_name}. "
            f"Supported agents: {', '.join(benchmark.supported_agents)}"
        )
        return 1

    # Route to appropriate benchmark runner
    if args.benchmark in ("swe-bench", "swe-bench-verified"):
        return run_swe_bench_eval(args)
    elif args.benchmark == "terminal-bench":
        return run_terminal_bench_eval(args)
    elif args.benchmark == "commit0":
        return run_commit0_eval(args)
    elif args.benchmark == "swe-bench-pro":
        # SWE-bench Pro uses similar flow to SWE-bench
        return run_swe_bench_eval(args)
    else:
        logging.error(f"Benchmark '{args.benchmark}' runner not implemented yet")
        return 1


# =============================================================================
# Main Entry Point
# =============================================================================

def main():
    parser = argparse.ArgumentParser(
        description="Run AI agent benchmarks with Agent Harbor",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__,
    )

    # Benchmark selection
    parser.add_argument(
        "--benchmark", "-b",
        choices=list(BENCHMARKS.keys()),
        help="Benchmark suite to run",
    )
    parser.add_argument(
        "--test", "-t",
        help="Specific test/instance to run (benchmark-specific format)",
    )
    parser.add_argument(
        "--list-benchmarks",
        action="store_true",
        help="List available benchmarks and exit",
    )
    parser.add_argument(
        "--list-tests",
        action="store_true",
        help="List available tests for the specified benchmark",
    )
    parser.add_argument(
        "--filter", "-f",
        help="Filter test list by keyword (used with --list-tests)",
    )
    parser.add_argument(
        "--limit",
        type=int,
        default=50,
        help="Maximum number of tests to show (default: 50, used with --list-tests)",
    )

    # Agent configuration
    parser.add_argument(
        "--agent", "-a",
        default="claude",
        choices=["claude", "codex", "goose", "opencode", "gemini"],
        help="Agent to use for evaluation (default: claude)",
    )
    parser.add_argument(
        "--model", "-m",
        help="Model to use (agent-specific, uses default if not specified)",
    )

    # Agent Harbor options
    parser.add_argument(
        "--use-ah-task",
        action="store_true",
        help="Use 'ah task' instead of 'ah agent start' for full task management",
    )
    parser.add_argument(
        "--sandbox",
        choices=["local", "devcontainer", "disabled"],
        default="local",
        help="Sandbox mode for ah task (default: local)",
    )
    parser.add_argument(
        "--fs-snapshots",
        choices=["auto", "zfs", "btrfs", "agentharborfs", "git", "disable"],
        default="auto",
        help="Filesystem snapshot provider (default: auto)",
    )
    parser.add_argument(
        "--working-copy",
        choices=["auto", "cow-overlay", "worktree", "in-place"],
        default="auto",
        help="Working copy mode (default: auto)",
    )
    parser.add_argument(
        "--release",
        action="store_true",
        help="Use release build of ah binary",
    )

    # Verification options
    parser.add_argument(
        "--skip-verify",
        action="store_true",
        help="Skip SWE-bench verification (just generate patch, don't run tests)",
    )
    parser.add_argument(
        "--verify-timeout",
        type=int,
        default=1800,
        help="Timeout in seconds for verification tests (default: 1800 = 30 min)",
    )

    # Output options
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print commands without executing",
    )
    parser.add_argument(
        "--output-dir", "-o",
        type=Path,
        help="Directory for evaluation outputs (default: auto-generated)",
    )
    parser.add_argument(
        "--verbose", "-v",
        action="store_true",
        help="Enable verbose logging",
    )

    args = parser.parse_args()

    # Setup logging
    log_level = logging.DEBUG if args.verbose else logging.INFO
    logging.basicConfig(
        level=log_level,
        format="%(asctime)s - %(levelname)s - %(message)s",
    )

    # Handle list commands
    if args.list_benchmarks:
        list_benchmarks()
        return 0

    if args.list_tests:
        if not args.benchmark:
            logging.error("--list-tests requires --benchmark")
            return 1

        # SWE-bench variants have dataset-based test listing
        if args.benchmark in ("swe-bench", "swe-bench-verified", "swe-bench-pro"):
            return list_swe_bench_tests(args.benchmark, args.filter, args.limit)

        # Other benchmarks: show documentation reference
        print(f"Test listing for {args.benchmark} not yet implemented")
        print("See benchmark documentation for available tests:")
        print(f"  {get_benchmark_path(BENCHMARKS[args.benchmark])}/README.md")
        return 0

    # Validate benchmark selection
    if not args.benchmark:
        logging.error("--benchmark is required")
        list_benchmarks()
        return 1

    # Run the benchmark
    return run_benchmark(args)


if __name__ == "__main__":
    sys.exit(main())
