#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The test wrapper takes one RunQuota lease and is the only CPU/memory authority.

reprobuild-pm milestone RQE-M6b (test_rqe_m6b_agent_harbor_no_second_authority);
reprobuild-pm spec/Build-Engine-And-Scheduler.md, "The T1/T2 Justfile idiom";
the public idiom: reprobuild docs/user-guide/runquota-in-justfiles.md.

`scripts/run-test-suite.sh`, the wrapper every nextest recipe goes through,
runs its command under one `runquota jobserver` lease (through
`scripts/runquota-bridge.sh`) and hands the grant to nextest
(`NEXTEST_TEST_THREADS`) and libtest (`RUST_TEST_THREADS`). Its former
`systemd-run --user --scope` memory cgroup is gone: `AH_TEST_MEMORY_LIMIT` is
now the memory the lease reserves. The Justfile puts the `jobserver` bridge
(`{{rqj}}`) on the test-binary builds that run before the wrapper, and the
`run` bridge (`{{rq-webui}}`) on the Playwright recipes. What is checked:

  - the real wrapper over a cargo workspace, against a private `runquotad`
    with 3 slots: sampled /proc, the peak number of `rustc` processes, of test
    processes, and of both together never exceeds the grant, and both peaks
    are above 1 (the bound is not met by running nothing); every test of the
    fixture ran, and saw the grant in `RUST_TEST_THREADS`;
  - no second authority: the wrapper never calls `systemd-run`, and the test
    processes stay in this test's own cgroup (no `run-*.scope`);
  - `runquota leases --json` shows the lease, 3000 milli-CPUs, reserving the
    16 GiB that `AH_TEST_MEMORY_LIMIT=16G` (the old scope's trigger) asks
    for, and the wrapper says it is a reservation and not a cap;
  - `--profile single` stays serial under a 3-slot lease (peak tests 1): the
    wrapper must not export `NEXTEST_TEST_THREADS`, which outranks the
    profile's `test-threads`;
  - a smaller `NEXTEST_TEST_THREADS` / `RUST_TEST_THREADS` the caller chose
    wins over the grant;
  - the nextest resource guard (`scripts/check-test-resource-guard.sh`)
    passes inside the wrapper, refuses a bare `cargo nextest run`, and no
    longer promises a cgroup cap; the real `.config/nextest.toml` and
    `.config/nextest-platform.toml` still wire it to every test;
  - the bridge itself: it leases when `runquota` has the verb, and runs the
    command unchanged (same exit status) with `RQ=` set, or when the
    `runquota` on PATH predates the verb;
  - statically, through `just --dry-run --no-deps` of a copy of the real
    Justfile: the three cargo-build recipes carry the `jobserver` bridge
    and the Playwright recipes the `run` bridge, once each.

Mutations (`--mutate NAME`), each applied to the staged copy only; the arm
exits 0 and prints MUTATION KILLED when the checks it targets fail, as they
must (any other failure alone does not count; see `MUTATIONS`):
`restore-cgroup` (the last wrapper on origin/agents that still has the
`systemd-run` scope), `bridge-off` (the bridge never finds RunQuota),
`justfile-no-bridge` (`{{rqj}}` / `{{rq-webui}}` deleted from the Justfile),
`serial-profile-ignored` (the wrapper exports `NEXTEST_TEST_THREADS` for
`--profile single` too).

WHAT IS STUBBED, AND WHY (docs/contributors/Designing-Automated-Tests.md):

  - `systemd-run` is a recording pass-through placed first on PATH. Whether
    the wrapper calls it at all is the observation under test, and a call
    cannot be seen otherwise once its scope has ended. It records its argv
    and then runs the real `systemd-run` (or, where there is none, the
    command after `--`), so in the `restore-cgroup` arm the old wrapper's
    scope is real and its test processes really sit in a `run-*.scope`.
  - The cargo workspace is a 12-crate fixture written here, not the
    151-member agent-harbor workspace: `just test-rust` there is hours of
    compilation, and what is under test is the wrapper and the bridge, which
    are the real files copied from this checkout (the whole `scripts/`
    directory, so every helper the wrapper calls is the real one). Each
    fixture test holds its slot for 0.3 s and each crate takes a visible
    moment to compile, so concurrency shows up in /proc samples. The
    fixture's own `.config/nextest.toml` carries the two pieces of the real
    one this depends on (the `resource-guard` setup script for `all()`, and
    `[profile.single] test-threads = 1`); the test checks the real file
    still has both.
  - In the bridge checks, a `runquota` that predates the verb is a three-line
    script that prints usage and exits 0, which is exactly what such a build
    does for any word (the probe exists because of it).

Everything else is real: `runquota`, a private `runquotad` (its own socket,
`RUNQUOTA_ENDPOINT_SCOPE=private`, so the host's daemon and budget are never
touched), cargo, rustc, cargo-nextest and just from the dev shell.

Not run, exit 3: when the `runquota` on PATH lacks the `run` or `jobserver`
verb, or `runquotad`, cargo, cargo-nextest or just is missing. CI's dev shell
has no such `runquota` today, so this is a local gate (see the
`test-runquota-bridge` recipe).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

GRANT = 3
DAEMON_MEMORY = 64 * 1024**3
MEMORY_LIMIT = "16G"
MEMORY_LIMIT_BYTES = 16 * 1024**3
CRATES = 12
TESTS_PER_CRATE = 4
HOLD_MS = 300
FUNCTIONS_PER_CRATE = 300
SAMPLE_INTERVAL = 0.004
CRATE_PREFIX = "rqfix_c"

EXIT_NOT_RUN = 3
#: Each mutation, and the checks it must fail. A mutation counts as killed only
#: when every one of these fails: a run that fails only for an unrelated reason
#: (a flaky build, a daemon that did not come up) says nothing about whether the
#: checks see the defect the mutation plants.
MUTATIONS = {
    "restore-cgroup": ("the wrapper never calls systemd-run", "test processes stay in the runner's own cgroup",
                       "peak test processes within the grant"),
    "bridge-off": ("peak rustc within the grant", "peak test processes within the grant",
                   "every test ran inside the lease"),
    "justfile-no-bridge": ("build-rust-test-binaries builds under the jobserver bridge",
                           "webui-test runs Playwright under the run bridge"),
    "serial-profile-ignored": ("--profile single stays serial under the lease",),
}

#: The cargo-build recipes that run before the wrapper, each with the
#: `jobserver` bridge directly in front of the build it starts.
JOBSERVER_RECIPES = {
    "build-mock-agent-acp-example": r'runquota-bridge\.sh" jobserver -- cargo build ',
    "build-rust-test-binaries": r'runquota-bridge\.sh" jobserver -- cargo build ',
    "build-fuse-test-binaries": r'runquota-bridge\.sh" jobserver -- \./scripts/build-fuse-test-binaries\.sh',
}
#: The recipes that run the main Playwright suite, each with the `run`
#: bridge at the top of its command chain.
WEBUI_RECIPES = (
    "webui-test",
    "webui-test-xvfb",
    "webui-test-wayland",
    "webui-test-wayland-sway",
    "webui-test-wayland-weston",
    "webui-test-wayland-cage",
    "webui-test-headless-record",
    "webui-test-ci",
    "webui-test-e2e",
    "webui-test-perf",
)
WEBUI_BRIDGE = r'runquota-bridge\.sh" run --width 1:2 -- (\./start-servers\.sh|\./scripts/xvfb-run-test\.sh|\./scripts/wayland-run-test\.sh)'


class Checks:
    """Named pass/fail results, printed as they are recorded."""

    def __init__(self) -> None:
        self.failed: list[str] = []
        self.count = 0

    def check(self, ok: bool, name: str, detail: str = "") -> bool:
        self.count += 1
        print(f"{'ok  ' if ok else 'FAIL'} {name}{': ' + detail if detail else ''}", flush=True)
        if not ok:
            self.failed.append(name)
        return ok


def not_run(reason: str) -> None:
    print(f"runquota_bridge_test: not run: {reason}", file=sys.stderr)
    sys.exit(EXIT_NOT_RUN)


def prerequisites() -> dict[str, str]:
    """The real tools the test needs, or exit 3 naming the one that is missing."""

    tools = {name: shutil.which(name) for name in ("runquota", "runquotad", "cargo", "cargo-nextest", "rustc", "just", "git")}
    missing = [name for name, path in tools.items() if not path]
    if missing:
        not_run(f"not on PATH: {', '.join(missing)} (run it through `just test-runquota-bridge`)")
    js = subprocess.run([tools["runquota"], "jobserver"], capture_output=True, text=True, timeout=60)
    if "runquota jobserver: missing command" not in js.stdout + js.stderr:
        not_run("the runquota on PATH has no `jobserver` verb")
    run = subprocess.run([tools["runquota"], "run", "--adapter", "list"], capture_output=True, text=True, timeout=60)
    if not run.stdout.startswith("adapters"):
        not_run("the runquota on PATH has no `run` verb")
    return tools  # type: ignore[return-value]


# -- the fixture ----------------------------------------------------------------


def crate_source(index: int) -> str:
    """A library that takes a visible moment to compile, with tests that each hold a slot."""

    functions = "\n".join(
        f"pub fn f{n}(v: &[u64]) -> u64 {{ v.iter().map(|x| x.wrapping_mul({n} + 1)).filter(|x| x % 3 != {n % 3})"
        f".map(|x| x.rotate_left({n % 61})).fold({n}u64, |a, b| a.wrapping_add(b)) }}"
        for n in range(FUNCTIONS_PER_CRATE)
    )
    tests = "\n".join(
        f"    #[test]\n    fn t{t}() {{\n        hold(\"c{index:02}_t{t}\");\n        assert_eq!(super::f0(&[]), 0);\n    }}"
        for t in range(TESTS_PER_CRATE)
    )
    return f"""// Fixture crate {index}: see tests/runquota_bridge_test.py.
{functions}

#[cfg(test)]
mod tests {{
    /// Records the environment the runner handed this test, then holds a
    /// runner slot for a moment so concurrent tests overlap in /proc.
    fn hold(name: &str) {{
        if let Ok(dir) = std::env::var("RQFIX_LOG") {{
            let var = |k: &str| std::env::var(k).unwrap_or_else(|_| "-".to_string());
            let line = format!(
                "RUNQUOTA_RUN_WIDTH={{}} RUST_TEST_THREADS={{}} NEXTEST_TEST_THREADS={{}}\\n",
                var("RUNQUOTA_RUN_WIDTH"),
                var("RUST_TEST_THREADS"),
                var("NEXTEST_TEST_THREADS"),
            );
            std::fs::write(std::path::Path::new(&dir).join(name), line).unwrap();
        }}
        std::thread::sleep(std::time::Duration::from_millis({HOLD_MS}));
    }}

{tests}
}}
"""


#: The two pieces of the real `.config/nextest.toml` the scenarios depend on.
FIXTURE_NEXTEST_TOML = """experimental = ["setup-scripts"]

[scripts.setup.resource-guard]
command = ['bash', 'scripts/check-test-resource-guard.sh']

[[profile.default.scripts]]
filter = 'all()'
setup = 'resource-guard'

[profile.single]
test-threads = 1
"""

SYSTEMD_RUN_SHIM = """#!/usr/bin/env bash
# Recording pass-through; see tests/runquota_bridge_test.py.
printf '%s\\n' "$*" >>"$RQFIX_SYSTEMD_RUN_CALLS"
if [[ -n "$RQFIX_REAL_SYSTEMD_RUN" ]]; then
  exec "$RQFIX_REAL_SYSTEMD_RUN" "$@"
fi
while [[ $# -gt 0 && "$1" != "--" ]]; do shift; done
shift
exec "$@"
"""

OLD_RUNQUOTA = """#!/bin/sh
echo 'usage: runquota COMMAND'
exit 0
"""


def git(*args: str, cwd: Path = ROOT) -> str:
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout


class Stage:
    """A staged checkout: the real scripts and Justfile beside the fixture workspace."""

    def __init__(self, base: Path) -> None:
        self.base = base
        self.repo = base / "repo"
        self.shim = base / "shim"
        self.logs = base / "logs"
        self.calls = base / "systemd-run.calls"
        for d in (self.repo, self.shim, self.logs, base / "tmpbase"):
            d.mkdir(parents=True)
        shutil.copytree(ROOT / "scripts", self.repo / "scripts", symlinks=True,
                        ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
        shutil.copy2(ROOT / "Justfile", self.repo / "Justfile")
        (self.repo / ".config").mkdir()
        (self.repo / ".config" / "nextest.toml").write_text(FIXTURE_NEXTEST_TOML)
        members = []
        for i in range(1, CRATES + 1):
            name = f"{CRATE_PREFIX}{i:02}"
            members.append(f'"crates/{name}"')
            crate = self.repo / "crates" / name
            (crate / "src").mkdir(parents=True)
            (crate / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\npublish = false\n'
            )
            (crate / "src" / "lib.rs").write_text(crate_source(i))
        (self.repo / "Cargo.toml").write_text(
            "[workspace]\nresolver = \"2\"\nmembers = [" + ", ".join(members) + "]\n"
        )
        shim = self.shim / "systemd-run"
        shim.write_text(SYSTEMD_RUN_SHIM)
        shim.chmod(0o755)
        self.calls.touch()
        git("init", "-q", cwd=self.repo)

    def replace(self, relative: str, old: str, new: str) -> None:
        """Applies a mutation to a staged file; a mutation that finds nothing to change is an error."""

        path = self.repo / relative
        text = path.read_text()
        if old not in text:
            print(f"runquota_bridge_test: cannot apply the mutation: {old!r} is not in {relative}", file=sys.stderr)
            sys.exit(2)
        path.write_text(text.replace(old, new))


# -- the private daemon -----------------------------------------------------------


class Daemon:
    def __init__(self, tools: dict[str, str], base: Path) -> None:
        self.client = tools["runquota"]
        rundir = base / "rq"
        rundir.mkdir(mode=0o700)
        self.socket = str(rundir / "rq.sock")
        self.env = {"RUNQUOTA_SOCKET": self.socket, "RUNQUOTA_ENDPOINT_SCOPE": "private"}
        env = {**os.environ, **self.env}
        self.log = rundir / "d.log"
        self.proc = subprocess.Popen(
            [tools["runquotad"], "--socket", self.socket, "--cpu-milli", str(GRANT * 1000),
             "--memory-bytes", str(DAEMON_MEMORY), "--estimate-db", str(rundir / "est.db"),
             "--observation-db", str(rundir / "obs.db"), "--no-write-stats", "--log-file", str(self.log)],
            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        deadline = time.monotonic() + 30
        while subprocess.run([self.client, "status"], env=env, capture_output=True).returncode != 0:
            if self.proc.poll() is not None or time.monotonic() > deadline:
                raise SystemExit(f"runquotad did not come up: {self.log.read_text() if self.log.exists() else ''}")
            time.sleep(0.2)

    def leases(self) -> list[dict]:
        out = subprocess.run([self.client, "leases", "--json"], env={**os.environ, **self.env},
                             capture_output=True, text=True, timeout=30)
        try:
            return json.loads(out.stdout).get("leases", [])
        except json.JSONDecodeError:
            return []

    def stop(self) -> None:
        self.proc.terminate()
        try:
            self.proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.proc.kill()


# -- sampling -------------------------------------------------------------------------


def own_cgroup() -> str:
    return Path("/proc/self/cgroup").read_text().strip()


class Sampler(threading.Thread):
    """Samples /proc for this fixture's rustc and test processes; polls the daemon's leases."""

    def __init__(self, target: Path, daemon: Daemon) -> None:
        super().__init__(daemon=True)
        self.target = str(target)
        self.daemon_ = daemon
        self.stop_event = threading.Event()
        self.peak_rustc = self.peak_tests = self.peak_both = 0
        self.samples = 0
        self.test_cgroups: set[str] = set()
        self.leases: dict[int, dict] = {}
        self.lease_thread = threading.Thread(target=self.poll_leases, daemon=True)

    def poll_leases(self) -> None:
        while not self.stop_event.is_set():
            for lease in self.daemon_.leases():
                self.leases[lease["id"]] = lease
            time.sleep(0.1)

    def classify(self, pid: str) -> str | None:
        try:
            argv = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
        except OSError:
            return None
        if not argv or not argv[0]:
            return None
        prog = os.path.basename(argv[0].decode(errors="replace"))
        if prog == "rustc":
            try:
                name = argv[argv.index(b"--crate-name") + 1].decode()
            except (ValueError, IndexError):
                return None
            return "rustc" if name.startswith(CRATE_PREFIX) else None
        if prog.startswith(CRATE_PREFIX) and argv[0].decode(errors="replace").startswith(self.target):
            if b"--exact" in argv and b"--list" not in argv:
                try:
                    self.test_cgroups.add(Path(f"/proc/{pid}/cgroup").read_text().strip())
                except OSError:
                    pass
                return "test"
        return None

    def run(self) -> None:
        self.lease_thread.start()
        while not self.stop_event.is_set():
            rustc = tests = 0
            for pid in os.listdir("/proc"):
                if not pid.isdigit():
                    continue
                kind = self.classify(pid)
                if kind == "rustc":
                    rustc += 1
                elif kind == "test":
                    tests += 1
            self.samples += 1
            self.peak_rustc = max(self.peak_rustc, rustc)
            self.peak_tests = max(self.peak_tests, tests)
            self.peak_both = max(self.peak_both, rustc + tests)
            time.sleep(SAMPLE_INTERVAL)

    def finish(self) -> None:
        self.stop_event.set()
        self.join(timeout=30)
        self.lease_thread.join(timeout=30)


# -- scenarios ------------------------------------------------------------------------


class Scenario:
    """One run of a command in the staged checkout, sampled throughout."""

    def __init__(self, stage: Stage, daemon: Daemon, label: str, argv: list[str],
                 extra_env: dict[str, str] | None = None, target: str = "main") -> None:
        self.label = label
        self.target = stage.base / f"target-{target}"
        self.envlog = stage.base / f"envlog-{label}"
        self.envlog.mkdir()
        calls_before = stage.calls.read_text()
        env = scenario_env(stage, daemon, self.target, self.envlog)
        env.update(extra_env or {})
        log = stage.logs / f"{label}.log"
        sampler = Sampler(self.target, daemon)
        sampler.start()
        started = time.monotonic()
        with open(log, "w") as out:
            proc = subprocess.run(argv, cwd=stage.repo, env=env, stdout=out, stderr=subprocess.STDOUT,
                                  stdin=subprocess.DEVNULL, timeout=1200)
        self.seconds = time.monotonic() - started
        sampler.finish()
        self.status = proc.returncode
        self.output = log.read_text(errors="replace")
        self.sampler = sampler
        self.shim_calls = stage.calls.read_text()[len(calls_before):].splitlines()
        self.test_env = {p.name: p.read_text().strip() for p in self.envlog.iterdir()}
        print(f"---- {label}: exit {self.status} in {self.seconds:.1f} s, {sampler.samples} samples, "
              f"peak rustc {sampler.peak_rustc}, peak tests {sampler.peak_tests}, together {sampler.peak_both}, "
              f"{len(self.test_env)} tests ran, {len(sampler.leases)} lease(s), "
              f"systemd-run calls {len(self.shim_calls)} (log {log})", flush=True)

    def tail(self, lines: int = 25) -> str:
        return "\n".join(self.output.splitlines()[-lines:])


def scenario_env(stage: Stage, daemon: Daemon, target: Path, envlog: Path) -> dict[str, str]:
    env = dict(os.environ)
    # What an enclosing test run, an enclosing lease or the caller's own
    # choices would otherwise leak into the scenario.
    for name in list(env):
        if name.startswith(("AH_TEST_", "RUNQUOTA_", "NEXTEST_")) or name in {
            "RQ", "MAKEFLAGS", "CARGO_MAKEFLAGS", "MFLAGS", "RUST_TEST_THREADS", "RUSTC_WRAPPER",
            "CARGO_BUILD_JOBS", "CARGO_TARGET_DIR", "TMUX_TEST_SOCKET", "AH_HOME",
        }:
            del env[name]
    real_systemd_run = shutil.which("systemd-run", path=os.environ.get("PATH", "")) or ""
    env.update(daemon.env)
    env.update({
        "PATH": f"{stage.shim}:{env['PATH']}",
        "RQFIX_SYSTEMD_RUN_CALLS": str(stage.calls),
        "RQFIX_REAL_SYSTEMD_RUN": real_systemd_run,
        "RQFIX_LOG": str(envlog),
        "CARGO_TARGET_DIR": str(target),
        "CARGO_INCREMENTAL": "0",
        "AH_TEST_MEMORY_LIMIT": MEMORY_LIMIT,
        "AH_TEST_TMPDIR_BASE": str(stage.base / "tmpbase"),
        # The fixture's target is a few hundred MB; do not tie the result to
        # this host's free space.
        "AH_TEST_MIN_FREE_DISK_GB": "none",
        "AH_TEST_AGENT_BINARY_PROBES_DONE": "1",
    })
    return env


def wrapper(stage: Stage, script: str) -> list[str]:
    """The shape of the Justfile's nextest recipes: the wrapper around `bash -c '<cargo nextest run ...>'`."""

    return [str(stage.repo / "scripts" / "run-test-suite.sh"), "bash", "-c", script]


def check_runs(checks: Checks, stage: Stage, daemon: Daemon) -> None:
    total = CRATES * TESTS_PER_CRATE

    main = Scenario(stage, daemon, "workspace", wrapper(stage, "cargo nextest run --workspace --no-fail-fast"))
    s = main.sampler
    checks.check(main.status == 0, "the wrapped workspace run passes", f"exit {main.status}\n{main.tail()}" if main.status else "")
    checks.check(len(main.test_env) == total, "every fixture test ran", f"{len(main.test_env)} of {total}")
    checks.check(s.peak_rustc <= GRANT, "peak rustc within the grant", f"{s.peak_rustc} against {GRANT}")
    checks.check(s.peak_tests <= GRANT, "peak test processes within the grant", f"{s.peak_tests} against {GRANT}")
    checks.check(s.peak_both <= GRANT, "peak rustc plus tests within the grant", f"{s.peak_both} against {GRANT}")
    checks.check(s.peak_rustc > 1 and s.peak_tests > 1, "both peaks above 1 (the bound is not met by running nothing)",
                 f"rustc {s.peak_rustc}, tests {s.peak_tests}")
    checks.check(not main.shim_calls, "the wrapper never calls systemd-run", "; ".join(main.shim_calls))
    own = own_cgroup()
    foreign = sorted(c for c in s.test_cgroups if c != own)
    checks.check(bool(s.test_cgroups) and not foreign, "test processes stay in the runner's own cgroup",
                 f"own {own}; others {foreign}" if foreign else own)
    widths = {line.split()[0] for line in main.test_env.values()}
    rust_threads = {line.split()[1] for line in main.test_env.values()}
    checks.check(widths == {f"RUNQUOTA_RUN_WIDTH={GRANT}"}, "every test ran inside the lease", str(sorted(widths)))
    checks.check(rust_threads == {f"RUST_TEST_THREADS={GRANT}"}, "libtest gets the grant", str(sorted(rust_threads)))
    reserved = [lease for lease in s.leases.values()
                if lease["resources"]["memory_bytes"] == MEMORY_LIMIT_BYTES
                and lease["resources"]["cpu_milli"] == GRANT * 1000]
    checks.check(len(reserved) == 1, f"one lease of {GRANT * 1000} milli reserving the {MEMORY_LIMIT} AH_TEST_MEMORY_LIMIT asks for",
                 json.dumps([lease["resources"] for lease in s.leases.values()]))
    checks.check("reservation" in main.output and "not a" in main.output and "cap" in main.output,
                 "the wrapper says the memory limit is a reservation, not a cap")
    checks.check("Tests must be run through scripts/run-test-suite.sh" not in main.output,
                 "the resource guard passes inside the wrapper")

    single = Scenario(stage, daemon, "single",
                      wrapper(stage, f"cargo nextest run --profile single -p {CRATE_PREFIX}01 -p {CRATE_PREFIX}02"))
    single_ok = single.status == 0 and len(single.test_env) == 2 * TESTS_PER_CRATE
    checks.check(single_ok, "the single-profile run passes",
                 f"exit {single.status}, {len(single.test_env)} tests" + ("" if single_ok else f"\n{single.tail()}"))
    checks.check({line.split()[0] for line in single.test_env.values()} == {f"RUNQUOTA_RUN_WIDTH={GRANT}"},
                 "the single-profile run is leased at the full grant")
    checks.check(single.sampler.peak_tests == 1, "--profile single stays serial under the lease",
                 f"peak tests {single.sampler.peak_tests}")

    capped = Scenario(stage, daemon, "caller-cap",
                      wrapper(stage, " ".join(["cargo nextest run"] + [f"-p {CRATE_PREFIX}{i:02}" for i in (3, 4, 5)])),
                      {"NEXTEST_TEST_THREADS": "2", "RUST_TEST_THREADS": "2"})
    checks.check(capped.status == 0, "the caller-capped run passes", f"exit {capped.status}\n{capped.tail()}" if capped.status else "")
    checks.check(capped.sampler.peak_tests == 2, "a smaller NEXTEST_TEST_THREADS the caller chose wins",
                 f"peak tests {capped.sampler.peak_tests}")
    checks.check({line.split()[1] for line in capped.test_env.values()} == {"RUST_TEST_THREADS=2"},
                 "a smaller RUST_TEST_THREADS the caller chose wins")

    bare = Scenario(stage, daemon, "bare", ["cargo", "nextest", "run", "-p", f"{CRATE_PREFIX}01"])
    checks.check(bare.status != 0 and "Tests must be run through scripts/run-test-suite.sh" in bare.output
                 and not bare.test_env, "a bare cargo nextest run is refused by the guard", f"exit {bare.status}")
    checks.check("cgroup" not in bare.output, "the guard no longer promises a cgroup cap")


def check_bridge(checks: Checks, stage: Stage, daemon: Daemon) -> None:
    bridge = str(stage.repo / "scripts" / "runquota-bridge.sh")
    env = scenario_env(stage, daemon, stage.base / "target-bridge", stage.base)
    probe = 'printf "fifo=%s width=%s\\n" "${RUNQUOTA_JOBSERVER_FIFO:-}" "${RUNQUOTA_RUN_WIDTH:-}"; exit 7'

    def run(argv: list[str], extra: dict[str, str] | None = None) -> subprocess.CompletedProcess:
        try:
            return subprocess.run(argv, env={**env, **(extra or {})}, capture_output=True, text=True, timeout=120)
        except OSError as error:
            return subprocess.CompletedProcess(argv, 126, "", str(error))

    leased = run([bridge, "jobserver", "--", "sh", "-c", probe])
    checks.check(leased.returncode == 7 and "fifo=/" in leased.stdout and f"width={GRANT}" in leased.stdout,
                 "the jobserver bridge leases and keeps the command's exit status",
                 f"exit {leased.returncode}: {leased.stdout.strip()} {leased.stderr.strip()}")
    width = run([bridge, "run", "--width", "1:2", "--", "sh", "-c", probe])
    checks.check(width.returncode == 7 and "width=2" in width.stdout, "the run bridge passes its width",
                 f"exit {width.returncode}: {width.stdout.strip()} {width.stderr.strip()}")
    off = run([bridge, "jobserver", "--", "sh", "-c", probe], {"RQ": ""})
    checks.check(off.returncode == 7 and "fifo= width=" in off.stdout, "RQ= runs the command unbridged",
                 f"exit {off.returncode}: {off.stdout.strip()} {off.stderr.strip()}")
    old_dir = stage.base / "old-runquota"
    old_dir.mkdir(exist_ok=True)
    (old_dir / "runquota").write_text(OLD_RUNQUOTA)
    (old_dir / "runquota").chmod(0o755)
    old = run([bridge, "jobserver", "--", "sh", "-c", probe], {"PATH": f"{old_dir}:{env['PATH']}"})
    checks.check(old.returncode == 7 and "fifo= width=" in old.stdout,
                 "a runquota without the verb: the command still runs, unbridged",
                 f"exit {old.returncode}: {old.stdout.strip()} {old.stderr.strip()}")


def check_justfile(checks: Checks, stage: Stage) -> None:
    justfile = stage.repo / "Justfile"

    def dry(recipe: str) -> str:
        out = subprocess.run(["just", "--justfile", str(justfile), "--working-directory", str(stage.repo),
                              "--dry-run", "--no-deps", recipe], capture_output=True, text=True, timeout=120)
        return out.stdout + out.stderr

    for recipe, pattern in JOBSERVER_RECIPES.items():
        text = dry(recipe)
        checks.check(re.search(pattern, text) is not None and text.count("runquota-bridge.sh") == 1,
                     f"{recipe} builds under the jobserver bridge", text.strip()[:400])
    for recipe in WEBUI_RECIPES:
        text = dry(recipe)
        checks.check(re.search(WEBUI_BRIDGE, text) is not None and text.count("runquota-bridge.sh") == 1,
                     f"{recipe} runs Playwright under the run bridge", text.strip()[:400])
    text = dry("test-rust")
    checks.check("run-test-suite.sh" in text and "runquota-bridge.sh" not in text,
                 "test-rust leaves the lease to the wrapper (one bridge per chain)")

    # The real nextest configurations still bind the guard to every test, and
    # `single` is still the serial profile the scenario above relies on.
    nextest = (ROOT / ".config" / "nextest.toml").read_text()
    platform = (ROOT / ".config" / "nextest-platform.toml").read_text()
    guard = re.compile(r"\[scripts\.setup\.resource-guard\]\ncommand = \['bash', '(\.\./)?scripts/check-test-resource-guard\.sh'\]")
    wired = re.compile(r"\[\[profile\.default\.scripts\]\]\nfilter = 'all\(\)'\nsetup = 'resource-guard'")
    checks.check(bool(guard.search(nextest) and wired.search(nextest)), ".config/nextest.toml still runs the guard for all()")
    checks.check(bool(guard.search(platform) and "setup = 'resource-guard'" in platform),
                 ".config/nextest-platform.toml still runs the guard")
    single = re.search(r"\[profile\.single\]\n(?:[^\[].*\n|\n)*?test-threads = 1\n", nextest)
    checks.check(single is not None, "[profile.single] is still test-threads = 1")


# -- mutations ------------------------------------------------------------------------


def wrapper_with_cgroup_scope() -> str:
    """The newest origin/agents version of the wrapper that still has the systemd-run scope."""

    marker = "systemd-run --user --scope"
    current = git("show", "origin/agents:scripts/run-test-suite.sh")
    if marker in current:
        return current
    for commit in git("log", "--format=%H", "-n", "200", "origin/agents", "--", "scripts/run-test-suite.sh").split():
        text = git("show", f"{commit}^:scripts/run-test-suite.sh")
        if marker in text:
            return text
    print("runquota_bridge_test: cannot apply the mutation: no origin/agents wrapper with the cgroup scope", file=sys.stderr)
    sys.exit(2)


def mutate(stage: Stage, name: str) -> None:
    if name == "restore-cgroup":
        (stage.repo / "scripts" / "run-test-suite.sh").write_text(wrapper_with_cgroup_scope())
    elif name == "bridge-off":
        stage.replace("scripts/runquota-bridge.sh", "bridge_verb_available() {\n", "bridge_verb_available() {\n  return 1\n")
    elif name == "justfile-no-bridge":
        path = stage.repo / "Justfile"
        text = path.read_text()
        mutated = re.sub(r"\{\{\s*(rqj|rq-webui)\s*\}\}\s*", "", text)
        mutated = re.sub(r'\brqj \+ " ', '"', mutated)
        if mutated == text:
            print("runquota_bridge_test: cannot apply the mutation: no bridge in the Justfile", file=sys.stderr)
            sys.exit(2)
        path.write_text(mutated)
    elif name == "serial-profile-ignored":
        stage.replace("scripts/run-test-suite.sh", "nextest_profile_pins_test_threads() {\n",
                      "nextest_profile_pins_test_threads() {\n  return 1\n")
    print(f"mutation applied: {name}", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--mutate", choices=MUTATIONS, help="apply a mutation to the staged copy; the checks must then fail")
    parser.add_argument("--keep", action="store_true", help="keep the staging directory")
    args = parser.parse_args()

    tools = prerequisites()
    # A Unix socket path is limited to about 100 bytes: a short parent.
    base = Path(tempfile.mkdtemp(prefix="rqb-", dir="/tmp"))
    base.chmod(0o700)
    daemon = None
    checks = Checks()
    try:
        stage = Stage(base)
        if args.mutate:
            mutate(stage, args.mutate)
        daemon = Daemon(tools, base)
        check_justfile(checks, stage)
        check_bridge(checks, stage, daemon)
        check_runs(checks, stage, daemon)
    finally:
        if daemon:
            daemon.stop()
        if args.keep:
            print(f"staging directory kept: {base}")
        else:
            shutil.rmtree(base, ignore_errors=True)

    if args.mutate:
        unfailed = [name for name in MUTATIONS[args.mutate] if name not in checks.failed]
        if not checks.failed:
            print(f"MUTATION SURVIVED ({args.mutate}): all {checks.count} checks passed")
            return 1
        if unfailed:
            print(f"MUTATION NOT KILLED FOR ITS REASON ({args.mutate}): {len(checks.failed)} of {checks.count} checks "
                  f"failed, but these passed: {', '.join(unfailed)}")
            return 1
        print(f"MUTATION KILLED ({args.mutate}): {len(checks.failed)} of {checks.count} checks failed, "
              f"including {', '.join(MUTATIONS[args.mutate])}")
        return 0
    if checks.failed:
        print(f"runquota_bridge_test: {len(checks.failed)} of {checks.count} checks failed: {', '.join(checks.failed)}")
        return 1
    print(f"runquota_bridge_test: all {checks.count} checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
