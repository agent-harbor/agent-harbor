#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for the landing queue, scripts/land_queue.py.

Design: metacraft-dev-guidelines ``policies/agents-landing-queue.md`` (§N
below). Every test runs against real git repositories in a temporary
directory:

* ``origin.git``, a bare repository standing in for GitHub, with ``agents``;
* ``records.git``, a bare record store (the registry and the bounce records);
* one clone per **session**, which pushes its registered branch, as an agent
  does;
* one checkout and one store clone per **queue instance**. The queue pushes
  with the checkout's own ``pre-push`` hook, exactly as in production.

**The stand-in, and why.** ``QueueTests`` install a *recording gate* as
the queue checkout's pre-push hook instead of the repository's hook set. The
real gate is a whole-workspace clippy taking minutes, and these tests need to
choose its verdict, its delay and its diagnostics to drive ordering, races,
attribution and timeouts. The recording gate fails a tree with a file
containing ``LINT`` (printing a rustc-style ``--> path:1:1``), fails the
combination of ``a.flag`` and ``b.flag`` at ``core.rs`` (an interaction
neither candidate's files show), can sleep or wait for the test, and logs
every tree it saw with its verdict. That log is how every test asserts the
policy's guarantee: each tip ``agents`` ever pointed to is a tree the gate
passed.

``RealGateTests`` drop the stand-in. They run the repository's real
``clippy-workspace`` hook (``scripts/hooks/clippy-push-gate.py`` and cargo
clippy, through prek) in the seven-crate fixture of
scripts/test_clippy_push_gate.py. They show that the queue's gate decides by
reverse dependencies, not by touched files:

* a docs-only candidate is not linted (rule 3);
* a crate change is linted;
* a candidate that breaks a crate it never touched, through a dependency,
  is caught;
* a lost race onto a docs-only interloper reuses the passed tree (rule 2);
* a registered branch pushed through the real hook under rule 0, from a
  worktree sharing the queue's pass cache, records no pass, so the queue's
  rule 2 takes the landed tip, never the candidate, as the passed side.

**The queue's clock, in two tests of the hold.** A hold's cap is half an hour,
which no test can wait for, and scaled down to seconds the result depended on
the host's load. ``ScriptedTime`` replaces the ``time`` module inside
``land_queue`` for them, so that the default times run in full, however slow
the host is.

**A second stand-in: GitHub's API.** ``GitHubAppTests`` serve the
installation-token endpoint from a local HTTP server, because a test cannot
call GitHub as a real App. Everything around it is real: the JWT is signed by
``openssl`` with a key generated for the test and verified with its public
half, and the token's git configuration is read back by ``git config
--get-urlmatch``, which is git's own URL matching.

**A fourth: the ``ah`` client that carries notices (§5.1).** Notices go
through ``ah session prompt`` to the Agent Harbor hub, addressed by the
session's handle. A test cannot run a hub with live fleet sessions on other
hosts, so ``QueueTests`` give the queue a stand-in ``ah`` that records each
invocation (its ``--server``, the handle, the message file's text and the
``--operation-id``) and accepts, refuses or hangs as the test chooses. What
the queue owns is exercised for real: which route it picks for a session on
another host and for one on its own host, the stable delivery id, the
fallback to the host's tmux window only for a local session, and that a
failure is counted without undoing the landing. The tmux fallback is a
recording command too, for the same reason as the ``ah`` stand-in.

**A third: the lock command.** ``repro workspace lock`` needs a whole
reprobuild workspace and publishes to a real record store, so the test of
§3.4's records below the tip passes a command that records only where it ran
and what was checked out: the two facts the queue is responsible for.

**A fifth: systemd's command-line expansion.** ``UnitFileTests`` check that
``scripts/land-queue.service`` and the template ``scripts/land-queue@.service``
start the queue they mean to, without running it. A test cannot start a user
unit, so it expands ``ExecStart`` as systemd.service(5) specifies (specifiers,
quotes, ``${VAR}`` within a word, ``$VAR`` alone split at whitespace) and hands
the queue's arguments to its own parser, ``build_parser``. The template's
start guard runs for real, in ``/bin/sh``.
"""

from __future__ import annotations

import base64
import contextlib
import dataclasses
import io
import json
import os
import re
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from typing import Callable
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts import land_queue as lq  # noqa: E402
from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

IDENTITY = {
    "GIT_AUTHOR_NAME": "Fixture",
    "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
    "GIT_COMMITTER_NAME": "Fixture",
    "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_EDITOR": "true",
    # Submodules over file:// (git >= 2.38 refuses them by default).
    "GIT_CONFIG_COUNT": "1",
    "GIT_CONFIG_KEY_0": "protocol.file.allow",
    "GIT_CONFIG_VALUE_0": "always",
}

#: The recording ``ah`` (see the module docstring): ``ah [--server S |
#: --api-base-url U] session prompt <handle> --message-file F --operation-id
#: ID``, and ``ah daemon status``. It refuses a handle listed in
#: ``control/refuse`` (``*`` refuses all) the way the hub does when no
#: transport reaches the session, in ``control/unknown`` with a 404, and in
#: ``control/conflict`` with a 409; it
#: sleeps for the seconds in ``control/ah-sleep`` first. Each prompt is logged
#: to ``control/ah.jsonl``, and its first line to ``messages.log``.
FAKE_AH = r'''#!/usr/bin/env python3
import json, sys, time
from pathlib import Path

CONTROL = Path({control!r})
# As the real CLI parses: --api-base-url is global (before the subcommand),
# --server belongs to `session prompt` (after it); either elsewhere is refused.
rest = sys.argv[1:]
opts, positional = {{}}, []
while rest:
    word = rest.pop(0)
    if word.startswith("--"):
        subcommand = positional[:1] == ["session"] and len(positional) >= 2
        if (word == "--api-base-url" and positional) or (word == "--server" and not subcommand):
            print(f"error: unexpected argument '{{word}}' found", file=sys.stderr)
            sys.exit(2)
        opts[word] = rest.pop(0)
    else:
        positional.append(word)
if positional[:2] == ["daemon", "status"]:
    print("running\npid=1\nrest=127.0.0.1:4242\n")
    sys.exit(0)
unknown = CONTROL / "unknown"
if positional[:2] == ["session", "show"]:
    # The hub's lookup by handle (register's check, §1): 404 for an unknown one.
    handle = positional[2]
    with open(CONTROL / "ah-show.jsonl", "a") as log:
        log.write(json.dumps({{"server": opts.get("--server"), "handle": handle}}) + "\n")
    if (CONTROL / "hub-down").exists():
        print("Error: Service Unavailable (HTTP 503)", file=sys.stderr)
        sys.exit(1)
    if unknown.exists() and ({{"*", handle}} & set(unknown.read_text().split())):
        print("Error: Session Not Found: Session with ID '" + handle + "' not found (HTTP 404)", file=sys.stderr)
        sys.exit(1)
    print(json.dumps({{"id": "00000000-0000-0000-0000-000000000001", "status": "running"}}))
    sys.exit(0)
assert positional[:2] == ["session", "prompt"], sys.argv
positional = positional[2:]
handle = positional[0]
message = Path(opts["--message-file"]).read_text()
pause = CONTROL / "ah-sleep"
if pause.exists():
    time.sleep(float(pause.read_text()))
call = {{"server": opts.get("--server"), "base": opts.get("--api-base-url"), "handle": handle, "message": message, "operation_id": opts.get("--operation-id"), "extra": positional[1:]}}
with open(CONTROL / "ah.jsonl", "a") as log:
    log.write(json.dumps(call) + "\n")
with open({messages!r}, "a") as log:
    log.write(handle + " " + message.splitlines()[0] + "\n")
refuse = CONTROL / "refuse"
if refuse.exists() and ({{"*", handle}} & set(refuse.read_text().split())):
    print("Error: the prompt was not delivered to session " + handle + ": structured_prompt_unavailable (no live prompt subscriber); delivery state rejected", file=sys.stderr)
    sys.exit(1)
if unknown.exists() and ({{"*", handle}} & set(unknown.read_text().split())):
    print("Error: Session Not Found: Session with ID '" + handle + "' not found (HTTP 404)", file=sys.stderr)
    sys.exit(1)
# The hub's own failures, as it words them (bare-004's journal, 2026-11-24).
origin = CONTROL / "origin-no-answer"
if origin.exists() and ({{"*", handle}} & set(origin.read_text().split())):
    print('Error: Service Unavailable: {{"code":"origin_no_answer","message":"the machine running this session did not answer"}} (HTTP 503)', file=sys.stderr)
    sys.exit(1)
behind = CONTROL / "behind"
if behind.exists() and ({{"*", handle}} & set(behind.read_text().split())):
    print("Error: Conflict: session routing changed before message delivery: delivery operation " + opts.get("--operation-id", "") + " is waiting behind an earlier ordered input (HTTP 409)", file=sys.stderr)
    sys.exit(1)
conflict = CONTROL / "conflict"
if conflict.exists() and ({{"*", handle}} & set(conflict.read_text().split())):
    print("Error: Conflict: stable operation id was reused with different input (HTTP 409)", file=sys.stderr)
    sys.exit(1)
print("accepted")
'''

#: The recording gate (see the module docstring). Paths are filled in per test.
GATE = r'''#!/usr/bin/env python3
# reprobuild hook dispatcher (the recording gate stands in for it: the queue verifies this marker, #493)
import subprocess, sys, time
from pathlib import Path

CONTROL = Path({control!r})
def git(*a):
    return subprocess.run(["git", *a], capture_output=True, text=True, check=True).stdout

refs = sys.stdin.read().split()
sha = refs[1]
tree = git("rev-parse", sha + "^{{tree}}").strip()
# Blobs only: a submodule's gitlink has no content to read here.
files = [line.split("\t", 1)[1] for line in git("ls-tree", "-r", sha).splitlines() if line.split()[1] == "blob"]
errors = []
for f in files:
    if "LINT" in git("show", f"{{sha}}:{{f}}"):
        errors.append(f"error: lint\n  --> {{f}}:1:1")
    if "NOLOC" in git("show", f"{{sha}}:{{f}}"):
        errors.append("error: something broke, no location")
if "a.flag" in files and "b.flag" in files:
    errors.append("error: interaction\n  --> core.rs:1:1")
def holds():
    listed = subprocess.run(["git", "ls-remote", sys.argv[1], "refs/landing/hold/*"], capture_output=True, text=True).stdout
    return " ".join(sorted(line.split("\t")[1] for line in listed.splitlines() if "\t" in line))
import os
with open(CONTROL / "holds.log", "a") as log:
    log.write(f"start {{time.time():.1f}} {{os.environ.get('AH_LANDING_HOLD_INSTANCE', '-')}} {{holds()}}\n")
# Whether this gate runs inside a RunQuota jobserver (GateLeaseTests), and a
# gate that ignores SIGTERM (a lint that does not stop when asked).
if (CONTROL / "ignore-term").exists():
    import signal
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    (CONTROL / "gate.pid").write_text(str(os.getpid()))
with open(CONTROL / "jobserver.log", "a") as log:
    log.write(f"{{time.time():.3f}} {{'fifo' if os.environ.get('RUNQUOTA_JOBSERVER_FIFO') else '-'}}\n")
delay = CONTROL / "sleep"
if delay.exists():
    until = time.time() + float(delay.read_text())
    while time.time() < until:
        time.sleep(0.25)
        with open(CONTROL / "holds.log", "a") as log:
            log.write(f"during {{time.time():.1f}} - {{holds()}}\n")
# A gate that lasts until the test ends it (ScriptedTime), however slow the host is.
gate_wait = CONTROL / "wait"
if gate_wait.exists():
    (CONTROL / "waiting").write_text("")
    while gate_wait.exists():
        time.sleep(0.05)
# A refusal by the reproducibility check of the queue's own workspace, after
# every gate hook passed: what ``repro check --mode=pre-push`` prints.
own = CONTROL / "refuse-own"
only_if = CONTROL / "refuse-own-if"  # refuse only a tree holding this file (a candidate's own lock)
refused = own.exists() and not errors and (not only_if.exists() or only_if.read_text().strip() in files)
times = CONTROL / "refuse-own-times"  # refuse only this many more pushes, then pass
if refused and times.exists():
    left = int(times.read_text().strip() or 0)
    refused = left > 0
    times.write_text(str(max(0, left - 1)))
with open(CONTROL / "gate.log", "a") as log:
    log.write(f"{{tree}} {{'fail' if errors else 'refused' if refused else 'pass'}}\n")
if errors:
    # prek's header for a failed hook, then the hook's own output.
    print("lint (whole workspace)..........Failed")
elif not refused:
    print("lint (whole workspace)..........Passed")
print("\n".join(errors))
if refused:
    print(own.read_text())
elif own.exists() and not only_if.exists() and errors:
    print(own.read_text())
sys.exit(1 if errors or refused else 0)
'''

#: What ``repro check --mode=pre-push`` printed when it refused the queue's own
#: push on nixos-ci-bare-004 (2026-11-19, log 20261119T123126Z), trimmed.
OWN_REFUSAL = (
    "repro check: committed solved-graph lock present (/q/agent-harbor/repro.lock)\n"
    "repro check: mode=pre-push project=agent-harbor branch=landing-queue-host\n"
    "repro check: agent-harbor: committed_lock_sibling_pin_stale \u2014 run `repro lock refresh /q/agent-harbor`, "
    "commit repro.lock, then re-push [reprobuild-packages (../reprobuild-packages): repro.lock pins adb067c4c366, "
    "checkout is at 29b7bb9bac83 (ahead)]\n"
    "repro check: lock coherence: 1 needing attention, 0 informational\n"
    "repro check:   agent-harbor: checked out b1d636f547c7\n"
    "repro check: info: /q/agent-harbor/flake.nix:186 pins input 'x' at 3536c2efdbb9; no reason stated\n"
    "error: failed to push some refs to 'https://github.com/agent-harbor/agent-harbor'\n"
)


#: What the managed pre-push dispatcher printed on nixos-ci-bare-004 after the
#: 2026-11-22 reboot (log 20261122T172839Z, trimmed): the queue's dev shell
#: resolved a newer ``repro`` than the one that installed the checkout's hooks,
#: so the dispatcher refused before ``repro check`` ran. Every gate hook passed.
HOOK_CONTRACT_REFUSAL = (
    "clippy-push-gate: tree bc2796deaa1d already passed with these lint inputs (as 23a9f5ca9272) -> nothing to lint\n"
    "repro hooks: pre-push: this hook could not be evaluated.\n"
    "repro hooks: The 'repro' it resolved does not generate this hook, so it cannot\n"
    "repro hooks: service it. The policy was never applied and has not objected to\n"
    "repro hooks: anything: this is a tooling mismatch on this machine.\n"
    "repro hooks:   resolved binary: /nix/store/b46a-reprobuild-0.2.31/bin/repro (resolved from PATH)\n"
    "repro hooks:   hook contract:   reprobuild.managed-hook.v1.pre-push.39e84556f8763de1\n"
    "repro hooks:      /nix/store/b46a-reprobuild-0.2.31/bin/repro hooks ensure --vcs /q/agent-harbor\n"
    "repro hooks: Do not reach for --no-verify: it also turns off the refusals that\n"
    "error: failed to push some refs to 'https://github.com/agent-harbor/agent-harbor'\n"
)


#: Moves `agents` to the commit named in `move-to` just before accepting a
#: push, so the push loses the race exactly as on GitHub ("cannot lock ref").
#: git refuses ref updates inside the push's object quarantine; the commit
#: moved to is already in the repository, so the update leaves it.
PRE_RECEIVE = r"""#!/bin/sh
# Only a push that updates agents loses the race; the queue's hold refs do not.
grep -q ' refs/heads/agents$' || exit 0
if [ -e "$GIT_DIR/move-to" ]; then
  env -u GIT_QUARANTINE_PATH git update-ref refs/heads/agents "$(cat "$GIT_DIR/move-to")" || exit 1
  rm -f "$GIT_DIR/move-to"
fi
# `reject` holds how many more pushes of agents the remote refuses after the
# pre-push hooks passed, as GitHub did on 2026-11-24 ("[remote rejected] (failed)").
if [ -e "$GIT_DIR/reject" ]; then
  left=$(cat "$GIT_DIR/reject")
  if [ "$left" -gt 0 ]; then
    echo $((left - 1)) > "$GIT_DIR/reject"
    echo "internal server error" >&2
    exit 1
  fi
fi
exit 0
"""

#: The end of the gate log of 2026-11-24 (20261124T065025Z-a88b843be192): every
#: hook passed and the check said OK, then GitHub refused the update.
REMOTE_REJECTION = (
    "repro check: mode=pre-push project=agent-harbor branch=landing-queue-host\n"
    "repro check: OK\n"
    "repro hooks: pre-push above was produced by /nix/store/b46a-reprobuild-0.2.31/bin/.reprobuild-wrapped (resolved from installing-build).\n"
    "remote: \n"
    "remote: GitHub found 725 vulnerabilities on agent-harbor/agent-harbor's default branch (24 critical, 310 high).\n"
    "remote: \n"
    "error: failed to push some refs to 'https://github.com/agent-harbor/agent-harbor'\n"
    "To https://github.com/agent-harbor/agent-harbor\n"
    "!\ta88b843be192da66c7acdfccd1d85f8547f54c60:refs/heads/agents\t[remote rejected] (failed)\n"
    "Done\n"
)


#: The repro hook's refusal of c86099edda01 (2026-11-25T15:47Z): every gate
#: hook passed, then its record-store publication got a GitHub 500.
LOCK_PUBLISH_500 = (
    "repro check: lock publication failed: git push origin HEAD:latest failed; verified local lock-only commit "
    "retained; check backend connectivity, credentials, and branch policy; git said: remote: Internal Server Error "
    "/ remote: Request ID D3BE:155430:8867874:C28B29B:6B0702FA\n"
    "repro check: mode=pre-push project=agent-harbor branch=landing-queue-host\n"
    "repro check: lock-publish-failure \u2014 run 'repro push' to publish the workspace lock to the manifest repo and re-push\n"
    "repro hooks: pre-push above was produced by /nix/store/4rqr-reprobuild-0.2.34/bin/reprobuild (resolved from installing-build).\n"
    "error: failed to push some refs to 'https://github.com/agent-harbor/agent-harbor'\n"
)



#: The gate log of 98cd8c77defb on nixos-ci-bare-004, 2026-12-15T13:33Z
#: (trimmed): every gate hook passed; the repro hook's lock record was
#: published (the store's ``latest`` had it), but the fetch right after the
#: push still saw the old tip. reprobuild 0.2.38 also printed its certificates
#: note, which the queue read as a dispatcher refusal.
LOCK_PUBLISH_RACE = (
    "repro hooks: certificates: no stored certificates for the 4 commit(s) this push introduces; nothing to propagate\n"
    "repro check: committed solved-graph lock present (/q/agent-harbor/repro.lock)\n"
    "safe remedy available: re-publish the workspace lock to the manifest repo \u2014 run `repro push`\n"
    "repro check: lock publication failed: push completed but local backend HEAD is not reachable from the "
    "fetched upstream tip\n"
    "repro check: mode=pre-push project=agent-harbor branch=landing-queue-host\n"
    "repro check: lock-publish-failure \u2014 run 'repro push' to publish the workspace lock to the manifest repo "
    "and re-push [push completed but local backend HEAD is not reachable from the fetched upstream tip]\n"
    "repro check: lock coherence is ADVISORY: nothing was blocked or changed\n"
    "repro hooks: pre-push above was produced by /nix/store/s6hx-reprobuild-0.2.38/bin/reprobuild (resolved from installing-build).\n"
    "error: failed to push some refs to 'https://github.com/agent-harbor/agent-harbor'\n"
)

class Harness:
    """Repositories, sessions and queue instances; shared by both test classes."""

    tmp: Path
    origin: Path
    records: Path

    def init_harness(self, seed_files: dict[str, str], seed_dir: Path | None = None) -> None:
        self.env = {**scrubbed_git_env(), **IDENTITY, "HOME": str(self.tmp / "home")}
        (self.tmp / "home").mkdir(exist_ok=True)
        patcher = mock.patch.dict(os.environ, self.env, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)

        self.origin = self.tmp / "origin.git"
        self.run_git(self.tmp, "init", "-q", "--bare", "-b", "agents", str(self.origin))
        # A reflog in the bare remote lists every tip `agents` ever had.
        self.run_git(self.origin, "config", "core.logAllRefUpdates", "always")
        hook = self.origin / "hooks" / "pre-receive"
        hook.write_text(PRE_RECEIVE)
        hook.chmod(0o755)
        seed = seed_dir or self.tmp / "seed"
        if seed_dir is None:
            seed.mkdir()
            self.run_git(seed, "init", "-q", "-b", "agents")
            self.write_commit(seed, seed_files, "seed")
        self.run_git(seed, "push", "-q", "--no-verify", str(self.origin), "HEAD:refs/heads/agents")

        self.records = self.tmp / "records.git"
        self.run_git(self.tmp, "init", "-q", "--bare", "-b", "latest", str(self.records))
        rseed = self.tmp / "records-seed"
        rseed.mkdir()
        self.run_git(rseed, "init", "-q", "-b", "latest")
        self.write_commit(rseed, {"README.md": "record store\n"}, "store")
        self.run_git(rseed, "push", "-q", str(self.records), "latest")
        self.manager_store = lq.Store(self.clone(self.records, "manager-store", "latest"))

    # -- helpers ----------------------------------------------------------

    def run_git(self, cwd: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, env=os.environ.copy())
        if check and result.returncode != 0:
            raise AssertionError(f"git {args} failed in {cwd}:\n{result.stdout}\n{result.stderr}")
        return result

    def out(self, cwd: Path, *args: str) -> str:
        return self.run_git(cwd, *args).stdout.strip()

    def clone(self, remote: Path, name: str, branch: str = "agents") -> Path:
        path = self.tmp / name
        self.run_git(self.tmp, "clone", "-q", "-b", branch, str(remote), str(path))
        return path

    def write_commit(self, repo: Path, files: dict[str, str | None], message: str, date: str | None = None) -> str:
        for rel, text in files.items():
            path = repo / rel
            if text is None:
                path.unlink()
                continue
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        self.run_git(repo, "add", "-A")
        env_date = {"GIT_COMMITTER_DATE": date, "GIT_AUTHOR_DATE": date} if date else {}
        with mock.patch.dict(os.environ, env_date):
            self.run_git(repo, "commit", "-q", "-m", message)
        return self.out(repo, "rev-parse", "HEAD")

    def session(self, name: str, register: bool = True) -> Path:
        """A session's clone on a new branch ``name`` cut from ``agents``, registered."""

        repo = self.clone(self.origin, f"session-{name}")
        self.run_git(repo, "checkout", "-q", "-b", name)
        if register:
            lq.register(self.manager_store, name, f"host-{name}:{name}@mgr", "test", allow_unbound=True)
        return repo

    def push(self, repo: Path, *files: tuple[str, str | None], message: str = "work", reviewed: bool = True) -> str:
        """Commits ``files`` and pushes the branch; a registered branch's new tip is reviewed (#492) unless not ``reviewed``."""

        sha = self.write_commit(repo, dict(files), message)
        branch = self.out(repo, "symbolic-ref", "--short", "HEAD")
        self.run_git(repo, "push", "-q", "--no-verify", "origin", f"HEAD:refs/heads/{branch}")
        if reviewed:
            self.review(branch, sha)
        return sha

    def review(self, branch: str, sha: str | None = None) -> None:
        """Binds ``branch``'s registration to ``sha`` (default: its tip on origin), as its manager would (#492).

        The longest review there is: some tests run the queue's clock a day ahead.
        """

        self.manager_store.refresh()
        reg = self.manager_store.registration(branch)
        if reg is None or reg.state != "active":
            return
        sha = sha or self.out(self.origin, "rev-parse", f"refs/heads/{branch}")
        lq.review(self.manager_store, branch, sha, "host-boss:reviewer", "reviewer@test", ttl=lq.REVIEW_TTL_MAX_SECONDS)

    def agents(self) -> str:
        return self.out(self.origin, "rev-parse", "refs/heads/agents")

    def first_parents(self, since: str) -> list[str]:
        return self.out(self.origin, "rev-list", "--first-parent", f"{since}..agents").split()

    def landed_snapshots(self, since: str) -> list[str]:
        """The ``Landing-Snapshot`` trailers on ``agents`` since ``since``, oldest first."""

        bodies = self.out(self.origin, "log", "--reverse", "--first-parent", "--format=%(trailers:key=Landing-Snapshot,valueonly)", f"{since}..agents")
        return [line.strip() for line in bodies.splitlines() if line.strip()]

    def bounce(self, branch: str, sha: str) -> dict | None:
        self.manager_store.refresh()
        path = self.manager_store.bounce_path(branch, sha)
        if not path.exists():
            return None
        import tomllib

        return tomllib.loads(path.read_text())


class ScriptedTime:
    """Stands in for the ``time`` module inside ``land_queue`` while a gate runs.

    The hold's lifetime, renewals, cap and gap are minutes. Run in real time
    they had to be scaled down to seconds, where a loaded host's slow pushes
    count as much as the times under test. Here the queue keeps its default
    times. The gate waits on ``control/wait`` instead of sleeping, and while it
    waits each pass of the gate loop moves the clock by ``TICK``, however long
    the pass really took. The gate ends once ``gate_seconds`` have passed on
    this clock. While it starts and while its push ends the clock stands still.
    Everything else (git, the hook, the refs on the remote) is real.

    ``samples`` holds, for each pass, the seconds since the gate began and the
    hold refs then on the remote.
    """

    TICK = 20.0

    def __init__(self, control: Path, holds: Callable[[], list[str]]) -> None:
        self.now = float(int(time.time()))
        self.control, self.holds = control, holds
        self.queue: lq.Queue | None = None
        self.gate_seconds = 0.0
        self.samples: list[tuple[float, list[str]]] = []

    def __getattr__(self, name: str):
        return getattr(time, name)  # strftime and the like

    def time(self) -> float:
        return self.now

    monotonic = time

    def start_gate(self, queue: lq.Queue, seconds: float) -> None:
        """Makes ``queue``'s next gate last ``seconds`` on this clock."""

        self.queue, self.gate_seconds, self.began, self.samples = queue, seconds, self.now, []
        (self.control / "waiting").unlink(missing_ok=True)
        (self.control / "wait").write_text("")

    def sleep(self, seconds: float) -> None:
        if self.queue is None or self.queue.gate_process is None:
            # A wait outside the gate loop has a deadline on this clock.
            self.now += seconds
            time.sleep(min(seconds, 0.05))
        elif not ((self.control / "wait").exists() and (self.control / "waiting").exists()):
            time.sleep(0.02)  # the gate is starting or ending; the loop ends with its process
        else:
            elapsed = self.now - self.began
            self.samples.append((elapsed, self.holds()))
            if elapsed >= self.gate_seconds:
                (self.control / "wait").unlink()
            else:
                self.now += self.TICK


class QueueTests(Harness, unittest.TestCase):
    """The queue's protocol, with the recording gate (see the module docstring)."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="land-queue-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.control = self.tmp / "control"
        self.control.mkdir()
        self.init_harness({"core.rs": "uses g\n", "defs.rs": "fn g\n", "README.md": "hello\n"})
        self.base = self.agents()
        self.interlopers: set[str] = set()
        self.messages = self.tmp / "messages.log"
        self.daemon_socket = self.control / "daemon.sock"  # its presence: a daemon runs here
        self.daemon_socket.write_text("")

    def gated_checkout(self, name: str) -> tuple[Path, Path]:
        """A queue instance's checkout, with the recording gate as its pre-push hook, and its store clone."""

        checkout = self.clone(self.origin, f"{name}-checkout")
        hook = checkout / ".git" / "hooks" / "pre-push"
        hook.write_text(GATE.format(control=str(self.control)))
        hook.chmod(0o755)
        return checkout, self.clone(self.records, f"{name}-store", "latest")

    def make_queue(self, name: str = "q", **overrides) -> lq.Queue:
        checkout, store = self.gated_checkout(name)
        ah = self.tmp / "fake-ah"
        if not ah.exists():
            ah.write_text(FAKE_AH.format(control=str(self.control), messages=str(self.messages)))
            ah.chmod(0o755)
        # fleet-campaign send, for this host (tmux.jsonl) and another
        # (fleet.jsonl): recorded. control/<log>-down makes it fail having
        # typed nothing (a window that is not there, an SSH hop the key cannot
        # make); control/<log>-stuck makes it fail as fleet-campaign does when
        # the text stays in the composer after its Enters.
        def fleet_send(log: str, down: str) -> list[str]:
            return [
                sys.executable,
                "-c",
                "import json, os, sys\n"
                f"if os.path.exists({str(self.control / down)!r}): sys.exit({down!r} + ': Permission denied (publickey).')\n"
                f"open({str(self.control / log)!r}, 'a').write(json.dumps(sys.argv[1:]) + chr(10))\n"
                f"stuck = {str(self.control / (log + '-stuck'))!r}\n"
                "if os.path.exists(stuck) and sys.argv[2] in open(stuck).read().split():\n"
                # The note stays in the composer, where the pane shows it.
                f"    open({str(self.control / 'screen')!r}, 'w').write("
                "'● Done.\\n' + chr(9472) * 40 + '\\n❯ ' + sys.argv[3] + '\\n' + chr(9472) * 40 + "
                "'\\n  ⏵⏵ bypass permissions on\\n')\n"
                "    sys.exit('fleet-campaign send: the note is still in the composer on ' + sys.argv[2] + "
                "' after Enter, C-m and Enter; not delivered')",
                "{host}",
                "{window}",
                "{message}",
            ]

        fallback = fleet_send("tmux.jsonl", "tmux-down")
        remote = fleet_send("fleet.jsonl", "fleet-down")
        # fleet-campaign status: recorded, and prints control/screen (the
        # session's pane) when it exists, as fleet-campaign does: without
        # blank lines and rules, its last eight lines.
        check = [
            sys.executable,
            "-c",
            "import json, os, sys\n"
            f"open({str(self.control / 'check.jsonl')!r}, 'a').write(json.dumps(sys.argv[1:]) + chr(10))\n"
            f"p = {str(self.control / 'screen')!r}\n"
            "lines = open(p).read().splitlines() if os.path.exists(p) else []\n"
            "print(chr(10).join([l for l in lines if l.strip() and not l.startswith(('─', '▔'))][-8:]))",
            "{host}",
            "{window}",
        ]
        # fleet-campaign send --keys Enter, pressed on a pane whose notice
        # stayed in its composer: recorded. control/submit-works holds the
        # number of the press that submits it: that press moves the
        # composer's text up into the transcript and leaves the composer
        # empty; control/submit-works-scrolls makes it leave only an empty composer
        # under a busy turn, the notice scrolled out of the pane's last
        # lines. Without either the pane never submits.
        submit = [
            sys.executable,
            "-c",
            "import json, os, sys\n"
            f"log = {str(self.control / 'submit.jsonl')!r}\n"
            "presses = len(open(log).read().splitlines()) + 1 if os.path.exists(log) else 1\n"
            "open(log, 'a').write(json.dumps(sys.argv[1:]) + chr(10))\n"
            f"works, screen = {str(self.control / 'submit-works')!r}, {str(self.control / 'screen')!r}\n"
            "if os.path.exists(works) and presses >= int(open(works).read()) and os.path.exists(screen):\n"
            "    rule = chr(9472) * 40\n"
            "    text = open(screen).read().replace('❯', '>')\n"
            "    if os.path.exists(works + '-scrolls'):\n"
            "        text = '● Bash(cargo test)\\n  ⎿  running 12 tests\\n  test a ... ok\\n'\n"
            "    open(screen, 'w').write(text + rule + '\\n❯ \\n' + rule + '\\n')\n"
            "print('sent keys (Enter) to %1')",
            "{host}",
            "{window}",
        ]
        config = dict(
            checkout=checkout,
            store=store,
            use_lease=False,
            lock_command=None,
            ah=[str(ah)],
            hub="test-hub",
            host="gate-host",
            daemon_socket=self.daemon_socket,
            notify=fallback,
            remote_notify=remote,
            notify_check=check,
            notify_check_delay=0,
            notify_submit=submit,
            notify_submit_tries=3,
            notify_submit_wait=0,
            # Generous: on a host at load ~40 a fake's Python start alone has
            # taken over 10 s, which read as a hub timeout (2026-11-25).
            notify_timeout=30,
            poll_seconds=0,
            git_timeout=60,
            # As many retries as the default, without the waits.
            push_retry_delays=(0.0,) * len(lq.Config.__dataclass_fields__["push_retry_delays"].default),
            instance=name,
            metrics_path=self.tmp / f"{name}.prom",
        )
        config.update(overrides)
        queue = lq.Queue(lq.Config(**config))
        queue.log = lambda m: None
        return queue

    def ah_calls(self, address: str | None = None) -> list[dict]:
        """Every ``ah session prompt`` the queue ran (for ``address`` only, if given), oldest first."""

        path = self.control / "ah.jsonl"
        if not path.exists():
            return []
        calls = [json.loads(line) for line in path.read_text().splitlines()]
        return [c for c in calls if address is None or c["handle"] == address]

    def sent(self, address: str) -> list[str]:
        """The whole messages the queue sent to ``address`` through ``ah``, oldest first."""

        return [c["message"] for c in self.ah_calls(address)]

    def full_notice(self, line: str) -> str:
        """The whole notice a one-line notice names (``Full notice: <host>:<path>``), or the line itself."""

        self.assertNotIn("\n", line, "a notice is sent as one line")
        match = re.search(r"Full notice: [^:\s]+:(\S+\.txt)$", line)
        return Path(match.group(1)).read_text(encoding="utf-8") if match else line

    def tmux_calls(self) -> list[list[str]]:
        """The local tmux fallback's invocations: [host, window, message]."""

        path = self.control / "tmux.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def fleet_calls(self) -> list[list[str]]:
        """The hub-independent fallback's invocations for another host: [host, window, message]."""

        path = self.control / "fleet.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def check_calls(self) -> list[list[str]]:
        """The composer checks the queue ran after a delivery through ah: [host, window]."""

        path = self.control / "check.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def submit_calls(self) -> list[list[str]]:
        """The Enters the queue pressed on a pane whose notice stayed in its composer: [host, window]."""

        path = self.control / "submit.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def store_remote(self) -> Path:
        return self.records

    def gate_log(self) -> list[tuple[str, str]]:
        path = self.control / "gate.log"
        if not path.exists():
            return []
        return [tuple(line.split()) for line in path.read_text().splitlines()]

    def assertEveryTipGated(self) -> None:
        """§ Decision: each tip `agents` pointed to since the seed is a tree the gate passed.

        The tips are the remote's reflog of `agents`; merges inside a batch
        were never tips, so they are not in it. A tip a test moved `agents`
        to directly (an interloper) is not the queue's and is skipped.
        """

        passed = {tree for tree, verdict in self.gate_log() if verdict == "pass"}
        tips = self.out(self.origin, "reflog", "--format=%H", "refs/heads/agents").split()
        self.assertTrue(tips)
        for commit in tips:
            if commit == self.base or commit in self.interlopers:
                continue
            tree = self.out(self.origin, "rev-parse", f"{commit}^{{tree}}")
            self.assertIn(tree, passed, f"agents pointed to {commit} without a passing gate on its tree")

    # -- landing -----------------------------------------------------------

    def test_a_registered_branch_lands_as_a_merge_onto_agents(self) -> None:
        s = self.session("feat")
        sha = self.push(s, ("feature.rs", "fn feature\n"))
        q = self.make_queue()
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        tip = self.agents()
        self.assertEqual(self.out(self.origin, "rev-parse", f"{tip}^1"), self.base, "first parent is the old agents tip")
        self.assertEqual(self.out(self.origin, "rev-parse", f"{tip}^2"), sha, "the session's commit keeps its SHA")
        reg = self.manager_store.registration("feat")
        self.manager_store.refresh()
        reg = self.manager_store.registration("feat")
        self.assertEqual((reg.last_landed_snapshot, reg.last_landed_merge), (sha, tip))
        self.assertEveryTipGated()
        self.assertIn("landing_landed_total 1", (self.tmp / "q.prom").read_text())

    def test_an_unregistered_branch_and_an_unmoved_tip_are_left_alone(self) -> None:
        s = self.session("loose", register=False)
        self.push(s, ("loose.rs", "fn loose\n"))
        q = self.make_queue()
        self.assertFalse(q.step())
        self.assertEqual(self.agents(), self.base)
        t = self.session("feat")
        self.push(t, ("f.rs", "fn f\n"))
        q.step()
        landed = self.agents()
        self.assertFalse(q.step(), "the same snapshot is not landed twice")
        self.assertEqual(self.agents(), landed)

    def test_a_batch_lands_in_arrival_order_with_one_gate_run(self) -> None:
        shas = []
        for name in ("one", "two", "three"):
            s = self.session(name)
            shas.append(self.push(s, (f"{name}.rs", f"fn {name}\n")))
            time.sleep(1.1)  # distinct arrival times
        q = self.make_queue()
        # Arrival order is the time the queue first sees a tip: seed it as if
        # the queue had seen them one by one.
        for i, name in enumerate(("one", "two", "three")):
            q.state["seen"][name] = {"sha": shas[i], "first_seen": 100.0 + i}
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), shas)
        self.assertEqual(len(self.gate_log()), 1)
        self.assertEveryTipGated()

    def test_each_merge_below_the_tip_is_locked_from_the_workspace_root(self) -> None:
        """§3.4: the push records the tip; the queue records each merge below it.

        ``repro workspace lock`` takes no commit and reads the workspace state
        from its working directory, so the queue checks each merge out and runs
        it from the workspace root (the store's ``<root>/.repro/records``). The
        stand-in lock command records where it ran and what was checked out.
        """

        shas = []
        for i, name in enumerate(("one", "two")):
            shas.append(self.push(self.session(name), (f"{name}.rs", f"fn {name}\n")))
        workspace = self.tmp / "queue-workspace"
        store = workspace / ".repro" / "records"
        store.parent.mkdir(parents=True)
        self.run_git(self.tmp, "clone", "-q", "-b", "latest", str(self.records), str(store))
        calls = self.tmp / "lock-calls"
        q = self.make_queue(store=store, lock_command=[
            sys.executable, "-c",
            "import os, subprocess, sys; head = subprocess.run(['git', '-C', sys.argv[2], 'rev-parse', 'HEAD'], "
            "capture_output=True, text=True, check=True).stdout.strip(); "
            "open(sys.argv[1], 'a').write(os.getcwd() + ' ' + head + chr(10))",
            str(calls), str(self.tmp / "q-checkout"),
        ])
        for i, name in enumerate(("one", "two")):
            q.state["seen"][name] = {"sha": shas[i], "first_seen": 100.0 + i}
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), shas)
        tip = self.agents()
        below = self.out(self.origin, "rev-parse", f"{tip}^1")
        self.assertEqual(calls.read_text().split(), [str(workspace), below])
        self.assertEqual(self.out(self.tmp / "q-checkout", "rev-parse", "HEAD"), tip, "the checkout is back at the tip")

    def test_a_landing_notifies_each_session_with_the_agents_commit_its_merge_and_the_gate_time(self) -> None:
        """§5: a driver learns of its landing without polling ``agents``."""

        shas = [self.push(self.session(name), (f"{name}.rs", f"fn {name}\n")) for name in ("one", "two")]
        q = self.make_queue(remote_notify=None)
        for i, name in enumerate(("one", "two")):
            q.state["seen"][name] = {"sha": shas[i], "first_seen": 100.0 + i}
        self.assertTrue(q.step())
        tip = self.agents()
        below = self.out(self.origin, "rev-parse", f"{tip}^1")
        for name, sha, merge in (("one", shas[0], below), ("two", shas[1], tip)):
            sent = self.sent(f"host-{name}:{name}@mgr")
            self.assertEqual(len(sent), 1, sent)
            notice = sent[0]
            self.assertTrue(notice.startswith(f"landing queue: {name} @ {sha[:12]} landed on agents in {tip[:12]}."), notice)
            self.assertIn(f"Its merge: {merge[:12]}", notice)
            self.assertRegex(notice, r"Gate: \d+ s for the landing push\.")
            self.assertIn(f"must contain {merge[:12]}", notice, "the R2 reminder names the merge")
        self.assertIn(f"below the batch tip {tip[:12]}", self.sent("host-one:one@mgr")[0])
        self.assertNotIn("below the batch tip", self.sent("host-two:two@mgr")[0])
        self.assertEqual(q.metrics["landing_notify_failures_total"], 0)

    # -- merge messages in a public history --------------------------------

    def set_repo_config(self, text: str) -> None:
        """Publishes ``landing/<repo>/config.toml`` to the record store, as an operator does."""

        def apply() -> list[Path]:
            path = self.manager_store.root / "config.toml"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
            return [path]

        self.manager_store.write(apply, "test: repository config")

    def merge_message(self, commit: str) -> str:
        """The commit's message exactly as stored: everything after the header."""

        return self.run_git(self.origin, "cat-file", "commit", commit).stdout.split("\n\n", 1)[1]

    def test_without_public_history_the_merge_message_is_unchanged(self) -> None:
        """agent-harbor's store sets no ``public_history``: its merges read exactly as before."""

        q = self.make_queue()
        for name, config in (("absent", None), ("other", 'mode = "direct"\n'), ("off", "public_history = false\n")):
            if config is not None:
                self.set_repo_config(config)
            sha = self.push(self.session(name), (f"{name}.rs", f"fn {name}\n"))
            self.assertTrue(q.step())
            self.assertEqual(self.merge_message(self.agents()), (
                f"Merge {name} ({sha[:12]}) into agents\n\n"
                f"Landed by the landing queue for session host-{name}:{name}@mgr.\n\n"
                f"Landing-Branch: {name}\nLanding-Snapshot: {sha}\n"
            ), config)
        self.assertEveryTipGated()

    def test_a_public_history_merge_names_no_session(self) -> None:
        self.set_repo_config('mode = "direct"\npublic_history = true\n')
        sha = self.push(self.session("feat"), ("feature.rs", "fn feature\n"))
        q = self.make_queue()
        self.assertTrue(q.step())
        message = self.merge_message(self.agents())
        self.assertEqual(message, (
            f"Merge feat ({sha[:12]}) into agents\n\n"
            "Landed by the landing queue.\n\n"
            f"Landing-Branch: feat\nLanding-Snapshot: {sha}\n"
        ))
        self.assertNotIn("host-feat", message)
        self.assertNotIn("@mgr", message)
        self.assertEqual(self.landed_snapshots(self.base), [sha], "the trailers still parse")
        self.assertEveryTipGated()

    def test_a_public_history_still_tells_the_session_by_its_handle_of_its_landing_and_its_bounce(self) -> None:
        """Notices and bounce records are private (the hub, the record store): they keep the session."""

        self.set_repo_config("public_history = true\n")
        a, b = self.session("a"), self.session("b")
        asha = self.push(a, ("README.md", "from a\n"))
        bsha = self.push(b, ("README.md", "from b\n"))
        q = self.make_queue(remote_notify=None)
        q.state["seen"] = {"a": {"sha": asha, "first_seen": 1}, "b": {"sha": bsha, "first_seen": 2}}
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [asha])
        landed = self.sent("host-a:a@mgr")
        self.assertEqual(len(landed), 1, landed)
        self.assertTrue(landed[0].startswith(f"landing queue: a @ {asha[:12]} landed on agents"), landed)
        q.step()  # b waited behind a (§3.2), and now conflicts with agents
        record = self.bounce("b", bsha)
        self.assertEqual((record["reason"], record["session"]), (lq.CONFLICT, "host-b:b@mgr"))
        self.assertEqual(len(self.sent("host-b:b@mgr")), 1)

    def test_a_malformed_public_history_is_a_queue_error_and_lands_nothing(self) -> None:
        """A typo on a public repository must stop landing, never publish session handles."""

        self.set_repo_config('public_history = "true"\n')
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr", remote_notify=None)
        q.step()
        self.assertEqual(self.agents(), self.base, "nothing landed")
        self.assertEqual(self.gate_log(), [], "nothing was gated")
        self.assertIsNone(self.bounce("one", one), "and no candidate is bounced for it")
        self.assertEqual(q.state["queue_error"]["codes"], ["public_history_malformed"])
        [alert] = self.sent("ops-host:ops@mgr")
        alert = self.full_notice(alert)
        self.assertIn("public_history", alert)
        self.assertIn("config.toml", alert)
        self.assertIn("landing_queue_errors_total 1", (self.tmp / "q.prom").read_text())
        self.assertFalse(q.step(), "the queue pauses after its own error")

        self.set_repo_config("public_history = true\n")
        q.suspect_until = 0.0
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [one], "the candidate lands once the setting is fixed")
        self.assertNotIn("host-one", self.merge_message(self.agents()))
        self.assertIsNone(q.state.get("queue_error"))
        self.assertEveryTipGated()

    def test_public_history_is_false_only_when_absent_or_false_and_fails_closed_otherwise(self) -> None:
        store = lq.Store(self.tmp / "settings-store")
        self.assertFalse(store.public_history(), "no config.toml")
        store.root.mkdir(parents=True)
        path = store.root / "config.toml"
        for text, expected in (
            ("public_history = true\n", True),
            ("public_history = false\n", False),
            ('mode = "queue"\n', False),
            ("", False),
        ):
            path.write_text(text)
            self.assertIs(store.public_history(), expected, text)
        for text in (
            'public_history = "true"\n',
            "public_history = 1\n",
            "public_history = [true]\n",
            "public_history = True\n",  # not TOML
        ):
            path.write_text(text)
            with self.assertRaises(lq.LandQueueError, msg=text) as raised:
                store.public_history()
            self.assertIn("public_history", str(raised.exception))
            self.assertIn(str(path), str(raised.exception))

    # -- notices by handle (§5.1, §5.2; §7 tests 16 and 17) ----------------

    def test_a_notice_to_a_session_on_another_host_goes_through_the_hub_by_handle(self) -> None:
        sha = self.push(self.session("feat"), ("feat.rs", "fn feat\n"))
        q = self.make_queue(remote_notify=None)
        self.assertTrue(q.step())
        tip = self.agents()
        calls = self.ah_calls()
        self.assertEqual(len(calls), 1, calls)
        call = calls[0]
        self.assertEqual(call["server"], "test-hub")
        self.assertEqual(call["handle"], "host-feat:feat@mgr")
        self.assertEqual(call["extra"], [])
        self.assertEqual(call["operation_id"], lq.notice_operation_id("landed", sha, call["message"]))
        self.assertIsNone(call["base"])
        self.assertTrue(call["message"].startswith(f"landing queue: feat @ {sha[:12]} landed"), call["message"])
        self.assertEqual(self.tmux_calls(), [], "no tmux or ssh for a session on another host")
        self.assertEqual(self.fleet_calls(), [], "no fleet-campaign route is configured")
        self.assertEqual(self.check_calls(), [], "checking another host's composer needs SSH, which the queue was not given")
        self.assertEqual(q.metrics["landing_notify_failures_total"], 0)

    def test_a_notice_neither_route_delivers_is_counted_and_the_landing_stands(self) -> None:
        (self.control / "refuse").write_text("host-feat:feat@mgr\n")
        (self.control / "fleet-down").write_text("")
        sha = self.push(self.session("feat"), ("feat.rs", "fn feat\n"))
        q = self.make_queue()
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        self.assertEqual(len(self.ah_calls()), 1, "the hub is tried once fleet-campaign typed nothing")
        self.assertEqual(self.tmux_calls(), [], "the local route is for a session on the queue's host only")
        self.assertEqual(q.metrics["landing_notify_failures_total"], 1)
        self.assertEqual(q.metrics["landing_notify_remote_fallbacks_total"], 0)

    # -- notices are one line, through the session's window (2026-11-27/29/30) --
    #
    # Three landing notices were typed into a driver's Claude Code composer
    # and never submitted: nixos-ci-bare-004:notif-routing@voice-mgr on
    # 2026-11-27 (this host's daemon) and 2026-11-29 (the hub), and
    # nixos-ci-bare-003:mobile-pwa@voice-mgr on 2026-11-30 (the hub, which
    # did not answer in 60 s). Each was a multi-line text. The driver sat
    # idle for hours, and no other note could reach it, because the text in
    # its composer makes fleet-campaign send refuse to type.

    def test_a_session_on_another_host_is_told_through_its_window_before_the_hub(self) -> None:
        sha = self.push(self.session("feat"), ("feat.rs", "fn feat\n"))
        q = self.make_queue()
        self.assertTrue(q.step())
        [(host, window, text)] = self.fleet_calls()
        self.assertEqual((host, window), ("host-feat", "feat@mgr"), "the handle's host and window")
        self.assertTrue(text.startswith(f"landing queue: feat @ {sha[:12]} landed"), text)
        self.assertEqual(self.ah_calls(), [], "fleet-campaign confirmed it: the hub is not asked")
        self.assertEqual(self.check_calls(), [], "fleet-campaign send checks its own composer")
        self.assertEqual(q.metrics["landing_notify_remote_fallbacks_total"], 1)
        self.assertEqual(q.metrics["landing_notify_failures_total"], 0)

    def test_the_hub_is_asked_only_when_fleet_campaign_typed_nothing(self) -> None:
        (self.control / "fleet-down").write_text("")
        sha = self.push(self.session("feat"), ("feat.rs", "fn feat\n"))
        q = self.make_queue()
        self.assertTrue(q.step())
        [call] = self.ah_calls()
        self.assertEqual(call["handle"], "host-feat:feat@mgr")
        self.assertNotIn("\n", call["message"], "one line")
        self.assertEqual(self.check_calls(), [["host-feat", "feat@mgr"]], "then its composer is checked")
        self.assertEqual(q.metrics["landing_notify_failures_total"], 0)
        self.assertEqual(self.landed_snapshots(self.base), [sha])

    def test_a_notice_left_in_the_composer_is_not_sent_again_and_its_manager_is_told(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet.jsonl-stuck").write_text("one@mgr\n")
        sha = self.push(repo, ("one.rs", "x\n"))
        q = self.make_queue()
        logged: list[str] = []
        q.log = logged.append
        self.assertTrue(q.step())
        self.assertEqual(self.ah_calls("host-one:one@mgr"), [], "a second copy would only pile onto the first")
        copies = [text for host, window, text in self.fleet_calls() if (host, window) == ("host-boss", "boss")]
        self.assertEqual(len(copies), 1, self.fleet_calls())
        self.assertIn("host-one:one@mgr", copies[0])
        self.assertIn("composer", copies[0], "the manager is told why: it is typed and not submitted")
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 1)
        self.assertTrue(any("still in the composer" in line for line in logged), logged)
        self.assertEqual(self.landed_snapshots(self.base), [sha])

    def test_a_notice_left_in_the_composer_is_submitted_and_counted_delivered(self) -> None:
        """inference-node@voice-mgr and mobile-pwa@voice-mgr on bare-003 (2026-12-04): fleet-campaign
        reported the notice stuck, and it sat typed in the composer for hours. The queue presses Enter
        on that pane and reads it back; once the transcript has the notice, it was delivered."""

        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet.jsonl-stuck").write_text("one@mgr\n")
        (self.control / "submit-works").write_text("1")
        sha = self.push(repo, ("one.rs", "x\n"))
        q = self.make_queue()
        logged: list[str] = []
        q.log = logged.append
        self.assertTrue(q.step())
        self.assertEqual(self.submit_calls(), [["host-one", "one@mgr"]], "one Enter, on the session's own pane")
        self.assertEqual(self.check_calls(), [["host-one", "one@mgr"]] * 2, "the pane is read before and after")
        self.assertEqual([w for _, w, _ in self.fleet_calls()], ["one@mgr"], "the manager is not told")
        self.assertEqual(self.ah_calls(), [], "nor is the notice sent again")
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 0)
        self.assertEqual(q.metrics["landing_notify_stuck_submitted_total"], 1)
        self.assertEqual(q.metrics["landing_notify_failures_total"], 0)
        self.assertEqual(q.metrics["landing_notify_manager_copies_total"], 0)
        self.assertEqual(len([line for line in logged if "press 1/3" in line]), 1, logged)
        self.assertTrue(any("submitted after 1 Enter" in line and "transcript shows it" in line for line in logged),
                        logged)
        self.assertEqual(self.landed_snapshots(self.base), [sha])

    def test_a_stuck_notice_is_pressed_again_until_its_pane_submits_it(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet.jsonl-stuck").write_text("one@mgr\n")
        (self.control / "submit-works").write_text("2")
        self.push(repo, ("one.rs", "x\n"))
        q = self.make_queue()
        logged: list[str] = []
        q.log = logged.append
        self.assertTrue(q.step())
        self.assertEqual(len(self.submit_calls()), 2)
        self.assertEqual(q.metrics["landing_notify_stuck_submitted_total"], 1)
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 0)
        self.assertEqual([w for _, w, _ in self.fleet_calls()], ["one@mgr"], "the manager is not told")
        self.assertTrue(any("press 2/3" in line for line in logged), logged)
        self.assertFalse(any("press 3/3" in line for line in logged), "no press once it left the composer")
        self.assertTrue(any("submitted after 2 Enter" in line for line in logged), logged)

    def test_a_pane_that_never_submits_ends_stuck_and_its_manager_is_told(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet.jsonl-stuck").write_text("one@mgr\n")
        self.push(repo, ("one.rs", "x\n"))
        q = self.make_queue()
        logged: list[str] = []
        q.log = logged.append
        self.assertTrue(q.step())
        self.assertEqual(self.submit_calls(), [["host-one", "one@mgr"]] * 3, "every try, then no more")
        self.assertEqual(len(self.check_calls()), 4, "the pane is read before each press and after the last")
        copies = [text for host, window, text in self.fleet_calls() if (host, window) == ("host-boss", "boss")]
        self.assertEqual(len(copies), 1, self.fleet_calls())
        self.assertIn("composer", copies[0])
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 1)
        self.assertEqual(q.metrics["landing_notify_stuck_submitted_total"], 0)
        self.assertEqual(q.metrics["landing_notify_manager_copies_total"], 1)
        for n in (1, 2, 3):
            self.assertTrue(any(f"press {n}/3" in line for line in logged), (n, logged))
        submit_index = max(i for i, line in enumerate(logged) if "still in the composer of host-one" in line
                           and "after 3 Enter" in line)
        failure_index = next(i for i, line in enumerate(logged) if line.startswith("could not notify host-one:one@mgr"))
        self.assertLess(submit_index, failure_index, "the manager copy comes only after the last press")

    def test_a_notice_scrolled_out_of_view_by_its_turn_counts_submitted_and_is_not_pressed_again(self) -> None:
        """The pane shows only its last lines: a turn the notice started can push it out of them."""

        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet.jsonl-stuck").write_text("one@mgr\n")
        (self.control / "submit-works").write_text("1")
        (self.control / "submit-works-scrolls").write_text("")
        self.push(repo, ("one.rs", "x\n"))
        q = self.make_queue()
        logged: list[str] = []
        q.log = logged.append
        self.assertTrue(q.step())
        self.assertEqual(len(self.submit_calls()), 1, "an Enter into the running turn would act on it")
        self.assertEqual(q.metrics["landing_notify_stuck_submitted_total"], 1)
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 0)
        self.assertEqual([w for _, w, _ in self.fleet_calls()], ["one@mgr"], "the manager is not told")
        self.assertTrue(any("not in the lines the pane shows" in line for line in logged), logged)

    def test_no_enter_is_pressed_on_a_pane_that_no_longer_holds_the_notice(self) -> None:
        """A menu or another draft in its place would take the Enter."""

        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet-down").write_text("")
        sha = self.push(repo, ("one.rs", "x\n"))
        rule = "─" * 40
        (self.control / "screen").write_text(
            f"● Done.\n{rule}\n❯ landing queue: one @ {sha[:12]} landed on agents in\n{rule}\n")
        menu = self.control / "menu"
        menu.write_text("Which one?\n❯ 1. Option A\n  2. Option B\nEnter to select · Esc to cancel\n")
        # The composer check after ah finds the notice; every later read
        # finds a menu in its place.
        check = [
            sys.executable,
            "-c",
            "import os, sys\n"
            f"n = {str(self.control / 'reads')!r}\n"
            "count = int(open(n).read()) + 1 if os.path.exists(n) else 1\n"
            "open(n, 'w').write(str(count))\n"
            f"print(open({str(self.control / 'screen')!r} if count == 1 else {str(menu)!r}).read())",
            "{host}",
            "{window}",
        ]
        q = self.make_queue(notify_check=check)
        self.assertTrue(q.step())
        self.assertGreaterEqual(int((self.control / "reads").read_text()), 2, "the pane was read again")
        self.assertEqual(self.submit_calls(), [], "never pressed: the second read found no notice to submit")
        self.assertEqual(q.metrics["landing_notify_stuck_submitted_total"], 0, "a menu over it is no proof")
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 1)
        self.assertEqual(len(self.sent("host-boss:boss")), 1, "so its manager is told")

    def test_no_enter_is_pressed_on_a_paste_in_the_composer(self) -> None:
        """Notices are one line: a paste placeholder there is someone else's draft, which Enter would submit."""

        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", allow_unbound=True)
        (self.control / "fleet-down").write_text("")
        (self.control / "submit-works").write_text("1")
        self.push(repo, ("one.rs", "x\n"))
        rule = "─" * 40
        (self.control / "screen").write_text(f"● Done.\n{rule}\n❯ [Pasted text #1 +12 lines]\n{rule}\n")
        q = self.make_queue()
        self.assertTrue(q.step())
        self.assertEqual(self.submit_calls(), [])
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 1)

    def test_no_enter_is_pressed_with_zero_tries(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet.jsonl-stuck").write_text("one@mgr\n")
        (self.control / "submit-works").write_text("1")
        self.push(repo, ("one.rs", "x\n"))
        q = self.make_queue(notify_submit_tries=0)
        self.assertTrue(q.step())
        self.assertEqual(self.submit_calls(), [])
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 1)

    def test_a_pane_whose_screen_cannot_be_read_is_not_pressed(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet.jsonl-stuck").write_text("one@mgr\n")
        (self.control / "submit-works").write_text("1")
        self.push(repo, ("one.rs", "x\n"))
        q = self.make_queue(notify_check=[sys.executable, "-c", "import sys; sys.exit('no such window')",
                                          "{host}", "{window}"])
        self.assertTrue(q.step())
        self.assertEqual(self.submit_calls(), [], "no Enter is pressed blind")
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 1)
        self.assertEqual(q.metrics["landing_notify_manager_copies_total"], 1)

    def test_no_enter_is_pressed_without_a_submit_template(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet.jsonl-stuck").write_text("one@mgr\n")
        self.push(repo, ("one.rs", "x\n"))
        q = self.make_queue(notify_submit=None)
        self.assertTrue(q.step())
        self.assertEqual(self.submit_calls(), [])
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 1)
        self.assertEqual(q.metrics["landing_notify_manager_copies_total"], 1)

    def test_a_notice_the_hub_left_in_the_composer_is_submitted_too(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet-down").write_text("")
        (self.control / "submit-works").write_text("1")
        sha = self.push(repo, ("one.rs", "x\n"))
        landing_line = f"landing queue: one @ {sha[:12]} landed on agents in"
        rule = "─" * 40
        (self.control / "screen").write_text(f"● Done.\n{rule}\n❯ {landing_line} 0123456789ab.\n{rule}\n")
        q = self.make_queue()
        self.assertTrue(q.step())
        self.assertEqual(self.submit_calls(), [["host-one", "one@mgr"]])
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 0)
        self.assertEqual(q.metrics["landing_notify_stuck_submitted_total"], 1)
        self.assertEqual(self.sent("host-boss:boss"), [], "the manager is not told")

    def test_a_notice_the_hub_typed_and_did_not_submit_is_found_in_the_composer(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "fleet-down").write_text("")
        sha = self.push(repo, ("one.rs", "x\n"))
        landing_line = f"landing queue: one @ {sha[:12]} landed on agents in"
        (self.control / "screen").write_text(
            "● Done.\n"
            "────────────────────────────────────────\n"
            f"❯ {landing_line} 0123456789ab. Its merge:\n"
            "  0123456789ab. Gate: 12 s for the landing push.\n"
            "────────────────────────────────────────\n"
            "  ⏵⏵ bypass permissions on (shift+tab to cycle)\n"
        )
        q = self.make_queue()
        self.assertTrue(q.step())
        self.assertEqual(len(self.ah_calls("host-one:one@mgr")), 1)
        self.assertEqual(len(self.submit_calls()), 3, "Enter is pressed before the manager is told")
        self.assertEqual(q.metrics["landing_notify_stuck_total"], 1)
        [copy] = self.sent("host-boss:boss")
        self.assertIn("composer", copy)

    def test_the_composer_reads_as_holding_a_notice_only_when_its_text_is_there(self) -> None:
        sent = "landing queue: feat @ 0123456789ab landed on agents in 0123456789ab. Its merge: 0123456789ab."
        rule = "─" * 40
        cases = {
            "empty": (f"● Done.\n{rule}\n❯ \n{rule}\n  ⏵⏵ bypass permissions on\n", False),
            "wrapped": (f"{rule}\n❯ {sent[:50]}\n  {sent[50:]}\n{rule}\n", True),
            "pasted": (f"{rule}\n❯ [Pasted text #1 +3 lines]\n{rule}\n", True),
            "older copy in the transcript only": (f"❯ {sent}\n● Merged.\n{rule}\n❯ \n{rule}\n", False),
            "no composer drawn": ("· Working… (12s · esc to interrupt)\n", False),
        }
        for name, (screen, holds) in cases.items():
            with self.subTest(name):
                self.assertEqual(lq.composer_holds(screen, sent), holds, screen)

    def test_the_transcript_shows_a_notice_only_above_an_empty_composer(self) -> None:
        sent = "landing queue: feat @ 0123456789ab landed on agents in 0123456789ab. Its merge: 0123456789ab."
        rule = "─" * 40
        cases = {
            "submitted": (f"> {sent[:50]}\n  {sent[50:]}\n● Merged.\n{rule}\n❯ \n{rule}\n", True),
            "still in the composer": (f"● Done.\n{rule}\n❯ {sent}\n{rule}\n", False),
            "in both": (f"> {sent}\n{rule}\n❯ {sent}\n{rule}\n", False),
            "neither": (f"● Done.\n{rule}\n❯ \n{rule}\n", False),
            "a turn running, the notice above": (
                f"❯ {sent}\n· Working… (3s · esc to interrupt)\n{rule}\n❯ \n{rule}\n", True),
            "nothing": ("", False),
        }
        for name, (screen, shown) in cases.items():
            with self.subTest(name):
                self.assertEqual(lq.transcript_shows(screen, sent), shown, screen)

    def test_a_session_on_the_queue_s_host_is_told_through_its_window_before_its_daemon(self) -> None:
        repo = self.session("local", register=False)
        lq.register(self.manager_store, "local", "Gate-Host.lan:local@mgr", "test", allow_unbound=True)
        q = self.make_queue()
        sha = self._land_local(repo, "one")
        self.assertTrue(q.step())
        [(host, window, text)] = self.tmux_calls()
        self.assertEqual((host, window), ("Gate-Host.lan", "local@mgr"))
        self.assertTrue(text.startswith(f"landing queue: local @ {sha[:12]} landed"), text)
        self.assertEqual(self.ah_calls(), [], "fleet-campaign confirmed it: the daemon is not asked")
        # Its window is not there: the daemon, then the composer is checked.
        (self.control / "tmux-down").write_text("")
        self._land_local(repo, "two")
        self.assertTrue(q.step())
        self.assertEqual([c["base"] for c in self.ah_calls()], ["http://127.0.0.1:4242"])
        self.assertEqual(self.check_calls(), [["Gate-Host.lan", "local@mgr"]])
        self.assertEqual(q.metrics["landing_notify_failures_total"], 0)

    def test_every_notice_is_one_line_and_a_longer_one_is_kept_in_a_file_it_names(self) -> None:
        bad = self.push(self.session("bad"), ("bad.rs", "LINT\n"))
        q = self.make_queue()
        q.step()
        record = self.bounce("bad", bad)
        self.assertEqual(record["reason"], lq.RED)
        [(_, _, text)] = self.fleet_calls()
        self.assertNotIn("\n", text, "one line: a multi-line paste is what stayed in the composer")
        self.assertIn(f"bad @ {bad[:12]} did not land", text)
        self.assertIn("Fix the failure on your branch", text, "what to do stays in the line")
        match = re.search(r"Full notice: gate-host:(\S+\.txt)", text)
        self.assertIsNotNone(match, text)
        full = Path(match.group(1)).read_text(encoding="utf-8")
        self.assertIn("--> bad.rs:1:1", full, "the diagnostics are in the file")
        self.assertTrue(full.startswith(f"landing queue: bad @ {bad[:12]} did not land"), full)

    def test_a_landing_notice_is_one_line_with_its_merge_and_the_r2_reminder(self) -> None:
        sha = self.push(self.session("feat"), ("feat.rs", "fn feat\n"))
        q = self.make_queue()
        self.assertTrue(q.step())
        [(_, _, text)] = self.fleet_calls()
        self.assertNotIn("\n", text)
        self.assertIn(f"feat @ {sha[:12]} landed", text)
        self.assertIn("Its merge:", text)
        self.assertIn("(R2)", text)
        self.assertNotIn("Full notice", text, "it fits on its line: no file")

    def test_with_no_hub_a_notice_to_another_host_goes_by_fleet_campaign(self) -> None:
        self.push(self.session("feat"), ("feat.rs", "fn feat\n"))
        q = self.make_queue(hub=None)
        self.assertTrue(q.step())
        self.assertEqual(self.ah_calls(), [])
        [(host, window, text)] = self.fleet_calls()
        self.assertEqual((host, window), ("host-feat", "feat@mgr"))

    def test_the_hub_independent_route_can_be_turned_off(self) -> None:
        (self.control / "origin-no-answer").write_text("*\n")
        self.push(self.session("feat"), ("feat.rs", "fn feat\n"))
        q = self.make_queue(remote_notify=None)
        self.assertTrue(q.step())
        self.assertEqual(self.fleet_calls(), [])
        self.assertEqual(q.metrics["landing_notify_failures_total"], 1)

    def test_run_sends_no_notice_over_ssh_unless_given_a_remote_fallback_template(self) -> None:
        checkout, store = self.gated_checkout("cli")
        configs = []

        class Recorder:
            def __init__(self, config):
                configs.append(config)

            def run(self, once):
                pass

        base = ["run", "--checkout", str(checkout), "--store", str(store), "--once"]
        with mock.patch.object(lq, "Queue", Recorder):
            self.assertEqual(lq.main(base), 0)
            self.assertEqual(lq.main([*base, "--remote-notify", "fleet-campaign send {host} {window} {message}"]), 0)
        self.assertIsNone(configs[0].remote_notify, "off by default: the queue has no SSH key (decision 7)")
        self.assertEqual(configs[1].remote_notify, ["fleet-campaign", "send", "{host}", "{window}", "{message}"])
        self.assertEqual(configs[0].notify_check, ["fleet-campaign", "status", "{host}", "{window}"])
        self.assertEqual(configs[0].notify_submit,
                         ["fleet-campaign", "send", "{host}", "{window}", "--keys", "--force", "Enter"])
        self.assertGreater(configs[0].notify_submit_tries, 1)
        self.assertGreater(configs[0].notify_submit_wait, 0, "the pane needs a moment to show the submitted note")
        self.assertGreater(configs[0].notify_check_delay, 0, "the hub types asynchronously: look after it has")

    def test_a_notice_that_hangs_times_out_and_is_counted(self) -> None:
        (self.control / "ah-sleep").write_text("5")
        (self.control / "fleet-down").write_text("")
        sha = self.push(self.session("feat"), ("feat.rs", "fn feat\n"))
        q = self.make_queue(notify_timeout=1)
        started = time.monotonic()
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        self.assertEqual(q.metrics["landing_notify_failures_total"], 1)
        self.assertLess(time.monotonic() - started, 60)

    def _land_local(self, repo: Path, name: str) -> str:
        self.run_git(repo, "fetch", "-q", "origin")
        self.run_git(repo, "merge", "-q", "--no-edit", "origin/agents")
        return self.push(repo, (f"{name}.rs", f"fn {name}\n"))

    def test_with_no_window_route_a_session_on_the_queue_s_host_is_told_through_its_daemon(self) -> None:
        repo = self.session("local", register=False)
        lq.register(self.manager_store, "local", "Gate-Host.lan:local@mgr", "test", allow_unbound=True)
        q = self.make_queue(notify=None)
        sha = self._land_local(repo, "one")
        self.assertTrue(q.step())
        calls = self.ah_calls()
        self.assertEqual([(c["server"], c["base"]) for c in calls], [(None, "http://127.0.0.1:4242")],
                         "the running daemon's REST address, so ah never starts a daemon; the qualifier matches without case or domain")
        self.assertTrue(calls[0]["message"].startswith(f"landing queue: local @ {sha[:12]} landed"))
        self.assertEqual(self.check_calls(), [["Gate-Host.lan", "local@mgr"]], "its composer is checked")
        # A conflict may hide a delivery: it counts as failed.
        (self.control / "conflict").write_text("*\n")
        self._land_local(repo, "two")
        self.assertTrue(q.step())
        # No daemon on the host: nothing, and ah is not asked to start one.
        (self.control / "conflict").unlink()
        self.daemon_socket.unlink()
        self._land_local(repo, "three")
        self.assertTrue(q.step())
        self.assertEqual(len(self.ah_calls()), 2, "no prompt without a daemon")
        self.assertEqual(self.tmux_calls(), [])
        self.assertEqual(q.metrics["landing_notify_failures_total"], 2)

    def test_a_notice_never_stops_the_queue(self) -> None:
        q = self.make_queue(remote_notify=None)
        before = q.metrics["landing_notify_failures_total"]
        q._send("host-x:x\x00@mgr", "a NUL in the handle reaches argv", "test notice", "landed", "a" * 40)
        self.assertEqual(q.metrics["landing_notify_failures_total"], before + 1)
        with mock.patch.object(lq.tempfile, "NamedTemporaryFile", side_effect=OSError("No space left on device")):
            q._send("host-x:x@mgr", "no room for the notice file", "test notice", "landed", "a" * 40)
        self.assertEqual(q.metrics["landing_notify_failures_total"], before + 2)

    def test_the_delivery_id_is_bound_to_the_text_and_fits_the_hub_for_any_hash(self) -> None:
        sha256 = "b" * 64
        a = lq.notice_operation_id("bounced", sha256, "text")
        self.assertEqual(a, lq.notice_operation_id("bounced", sha256, "text"))
        self.assertNotEqual(a, lq.notice_operation_id("bounced", sha256, "other text"))
        self.assertRegex(a, r"^[A-Za-z0-9._:-]{1,128}$")

    def test_a_bounce_notice_carries_a_stable_delivery_id(self) -> None:
        a, b = self.session("a"), self.session("b")
        self.push(a, ("README.md", "from a\n"))
        bsha = self.push(b, ("README.md", "from b\n"))
        q = self.make_queue(remote_notify=None)
        q.state["seen"] = {"a": {"sha": self.out(a, "rev-parse", "HEAD"), "first_seen": 1}, "b": {"sha": bsha, "first_seen": 2}}
        q.step()
        q.step()  # b waited behind a (§3.2), and now conflicts with agents
        calls = self.ah_calls("host-b:b@mgr")
        self.assertEqual(len(calls), 1, calls)
        self.assertEqual(calls[0]["server"], "test-hub")
        # The id is bound to the whole notice, which the line names by that id.
        match = re.search(r"Full notice: gate-host:(\S+)\.txt", calls[0]["message"])
        self.assertIsNotNone(match, calls[0]["message"])
        full = Path(match.group(1) + ".txt").read_text(encoding="utf-8").strip()
        self.assertEqual(calls[0]["operation_id"], lq.notice_operation_id("bounced", bsha, full))
        self.assertEqual(Path(match.group(1)).name, calls[0]["operation_id"])

    def test_a_landing_another_instance_already_recorded_is_neither_counted_nor_announced(self) -> None:
        """§5.2: a failover's second instance lands the identical merge; it records nothing more."""

        sha = self.push(self.session("feat"), ("feat.rs", "fn feat\n"))
        q1 = self.make_queue("q1", remote_notify=None)
        self.assertTrue(q1.step())
        tip = self.agents()
        q2 = self.make_queue("q2", state_dir=self.tmp / "q2-state", remote_notify=None)
        merged = [lq.Merged(lq.Candidate("feat", sha, "host-feat:feat@mgr", 0), tip)]
        q2.record_landed(merged, tip, lq.GateTime(1.0, 1.0, 0))
        self.assertEqual(q2.metrics["landing_landed_total"], 0)
        self.assertEqual(len(self.ah_calls("host-feat:feat@mgr")), 1, "one notice, from the instance that recorded it")
        # A restarted queue recovering a batch its predecessor recorded does the same.
        q3 = self.make_queue("q3", state_dir=self.tmp / "q3-state", remote_notify=None)
        q3.state["in_flight"] = {"base": self.base, "tip": tip, "merged": [{"branch": "feat", "sha": sha, "session": "host-feat:feat@mgr", "merge": tip}]}
        q3.recover()
        self.assertEqual(q3.metrics["landing_landed_total"], 0)
        self.assertEqual(len(self.ah_calls("host-feat:feat@mgr")), 1)
        self.assertIsNone(q3.state["in_flight"])
        self.assertEqual(q3.state["handled"].get("feat"), sha, "it is still marked handled")

    def test_a_bounce_another_instance_already_published_is_neither_counted_nor_sent(self) -> None:
        a, b = self.session("a"), self.session("b")
        self.push(a, ("README.md", "from a\n"))
        bsha = self.push(b, ("README.md", "from b\n"))
        q1 = self.make_queue("q1", remote_notify=None)
        q1.state["seen"] = {"a": {"sha": self.out(a, "rev-parse", "HEAD"), "first_seen": 1}, "b": {"sha": bsha, "first_seen": 2}}
        q1.step()
        q1.step()  # b waited behind a (§3.2), and now conflicts with agents
        self.assertEqual(len(self.ah_calls("host-b:b@mgr")), 1)
        q2 = self.make_queue("q2", state_dir=self.tmp / "q2-state", remote_notify=None)
        bounce = lq.Bounce(branch="b", snapshot=bsha, reason=lq.CONFLICT, detail="README.md", tried_against=self.agents(), session="host-b:b@mgr", at="later")
        q2.publish_bounces([bounce])
        self.assertEqual(q2.metrics.get(f'landing_bounces_total{{reason="{lq.CONFLICT}"}}', 0), 0)
        self.assertEqual(len(self.ah_calls("host-b:b@mgr")), 1)
        self.assertEqual(q2.state["handled"].get("b"), bsha)
        # A bounce of the same snapshot for another reason is a new outcome.
        again = dataclasses.replace(bounce, reason=lq.RED, detail="error")
        q2.publish_bounces([again])
        self.assertEqual(len(self.ah_calls("host-b:b@mgr")), 2)

    def test_batch_max_bounds_a_batch(self) -> None:
        for name in ("a1", "a2", "a3"):
            self.push(self.session(name), (f"{name}.rs", "x\n"))
        q = self.make_queue(batch_max=2)
        q.step()
        self.assertEqual(len(self.landed_snapshots(self.base)), 2)
        q.step()
        self.assertEqual(len(self.landed_snapshots(self.base)), 3)
        self.assertEqual(len(self.gate_log()), 2)

    # -- the branch interval (§3.8) ----------------------------------------

    def metric(self, name: str, queue: str = "q") -> float:
        for line in (self.tmp / f"{queue}.prom").read_text().splitlines():
            key, _, value = line.partition(" ")
            if key == name:
                return float(value)
        self.fail(f"no {name} in the metrics")

    def test_the_branch_interval_defers_a_branch_s_next_landing_without_bouncing_it(self) -> None:
        clock = [time.time()]
        s = self.session("feat")
        self.push(s, ("one.rs", "fn one\n"))
        q = self.make_queue(min_interval=3600, clock=lambda: clock[0])
        q.step()
        landed = self.agents()
        self.run_git(s, "pull", "-q", "--no-rebase", "origin", "agents")
        second = self.push(s, ("two.rs", "fn two\n"))
        clock[0] += 1800
        self.assertFalse(q.step())
        self.assertEqual(self.agents(), landed, "half the interval: not yet")
        self.assertIsNone(self.bounce("feat", second))
        self.assertEqual(self.metric("landing_deferred_candidates"), 1)
        self.assertEqual(self.metric("landing_queue_depth"), 0, "a deferred snapshot is not lag")
        self.assertEqual(self.metric("landing_branch_interval_seconds"), 3600)
        clock[0] += 1801
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base)[-1], second)
        self.assertEveryTipGated()

    def test_an_R2_bounce_during_the_interval_names_the_branch_s_newest_tip(self) -> None:
        """§3.8: R2 is checked on the current tip every round, before any deferral.

        A deferral remembers no snapshot, so a bounce always names the tip the
        branch has at that round, never one it has since replaced; and the
        session hears of the violation at once, not when the interval ends.
        """

        clock = [time.time()]
        s = self.session("feat")
        self.push(s, ("one.rs", "fn one\n"))
        q = self.make_queue(min_interval=3600, clock=lambda: clock[0])
        q.step()
        landed = self.agents()
        stale = self.push(s, ("two.rs", "fn two\n"))  # no pull of agents: lacks the landing merge
        newer = self.push(s, ("three.rs", "fn three\n"))
        clock[0] += 60
        self.assertTrue(q.step(), "a bounce is work done")
        self.assertIsNone(self.bounce("feat", stale), "a replaced tip is never bounced")
        self.assertEqual(self.bounce("feat", newer)["reason"], lq.R2, "bounced inside the interval")
        newest = self.push(s, ("four.rs", "fn four\n"))
        clock[0] += 60
        self.assertTrue(q.step())
        self.assertEqual(self.bounce("feat", newest)["reason"], lq.R2)
        self.run_git(s, "pull", "-q", "--no-rebase", "--no-edit", "origin", "agents")
        self.run_git(s, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/feat")
        fixed = self.out(s, "rev-parse", "HEAD")
        self.review("feat", fixed)
        clock[0] += 60
        self.assertFalse(q.step())
        self.assertIsNone(self.bounce("feat", fixed))
        self.assertEqual(self.metric("landing_deferred_candidates"), 1, "the fixed tip waits out the interval")
        self.assertEqual(self.agents(), landed)
        clock[0] += 3600
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base)[-1], fixed)
        self.assertEveryTipGated()

    def test_the_interval_rises_while_the_queue_is_behind_and_relaxes_once_it_catches_up(self) -> None:
        clock = [time.time()]
        for name in ("b1", "b2", "b3", "b4"):
            self.push(self.session(name), (f"{name}.rs", "x\n"))
        q = self.make_queue(batch_max=1, clock=lambda: clock[0])
        interval = lambda: self.metric("landing_branch_interval_seconds")  # noqa: E731
        q.step()  # four ready for batches of one: behind
        self.assertEqual(interval(), q.c.interval_step)
        q.step()  # still behind, but one raise per adapt_period
        self.assertEqual(interval(), q.c.interval_step)
        clock[0] += q.c.adapt_period + 1
        q.step()  # two left, still more than a batch: raised again
        self.assertEqual(interval(), 2 * q.c.interval_step)
        q.step()
        self.assertEqual(len(self.landed_snapshots(self.base)), 4)
        self.assertEqual(self.metric("landing_interval_raises_total"), 2)
        q.step()  # caught up: the relax waits a period
        self.assertEqual(interval(), 2 * q.c.interval_step)
        clock[0] += q.c.adapt_period + 1
        q.step()
        self.assertEqual(interval(), q.c.interval_step)
        clock[0] += q.c.adapt_period + 1
        q.step()
        self.assertEqual(interval(), 0, "back to the operator's setting")
        self.assertEqual(self.metric("landing_interval_relaxes_total"), 2)
        # The interval survives a restart (the queue's state file).
        self.assertEqual(self.make_queue("q2", state_dir=q.c.state_dir).interval, 0)

    def test_the_interval_never_relaxes_below_the_operator_setting(self) -> None:
        clock = [time.time()]
        q = self.make_queue(min_interval=600, clock=lambda: clock[0])
        q.state["interval"] = 1200
        q.state["interval_changed_at"] = clock[0]
        q.step()
        clock[0] += q.c.adapt_period + 1
        q.step()
        self.assertEqual(q.interval, 600)
        clock[0] += 10 * q.c.adapt_period
        q.step()
        self.assertEqual(q.interval, 600)

    # -- compare-and-swap (§3.4) ------------------------------------------

    def test_two_concurrent_queue_instances_land_each_snapshot_once_and_only_gated_trees(self) -> None:
        (self.control / "sleep").write_text("0.6")
        expected = {}
        for i in range(6):
            name = f"c{i}"
            expected[name] = self.push(self.session(name), (f"{name}.rs", f"fn {name}\n"))
        q1 = self.make_queue("q1", batch_max=2)
        q2 = self.make_queue("q2", batch_max=2)
        errors: list[BaseException] = []

        def drive(q: lq.Queue) -> None:
            try:
                for _ in range(12):
                    q.step()
                    if set(self.landed_snapshots(self.base)) >= set(expected.values()):
                        return
            except BaseException as error:  # surfaced in the main thread
                errors.append(error)

        threads = [threading.Thread(target=drive, args=(q,)) for q in (q1, q2)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=300)
        self.assertEqual(errors, [])
        landed = self.landed_snapshots(self.base)
        self.assertEqual(sorted(landed), sorted(expected.values()), "every snapshot landed exactly once")
        # Only fast-forwards: the first-parent chain from the seed is unbroken.
        self.assertTrue(lq.is_ancestor(self.origin, self.base, self.agents()))
        self.assertEveryTipGated()
        # Both raced: each gated at least once. Which of them wins a race is
        # the scheduler's choice (under heavy load one can win them all), and
        # the guarantees above hold either way.
        self.assertGreater(q1.metrics["landing_gate_runs_total"], 0)
        self.assertGreater(q2.metrics["landing_gate_runs_total"], 0)
        for name, sha in expected.items():
            self.assertIsNone(self.bounce(name, sha))

    def test_a_lost_race_is_merged_again_and_retried_not_bounced(self) -> None:
        sha = self.push(self.session("feat"), ("feature.rs", "fn feature\n"))
        other = self.clone(self.origin, "interloper")
        interloper = self.write_commit(other, {"NOTES.md": "direct push\n"}, "direct")
        self.run_git(other, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/interloper")
        (self.origin / "move-to").write_text(interloper)
        self.interlopers.add(interloper)
        q = self.make_queue(remote_notify=None)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        self.assertEqual(self.out(self.origin, "rev-parse", "agents^1"), interloper)
        self.assertEveryTipGated()
        self.assertEqual(q.metrics["landing_lost_races_total"], 1)
        self.assertIsNone(self.bounce("feat", sha))
        self.assertEqual(len(self.gate_log()), 2, "the new tree is gated again")
        (notice,) = self.sent("host-feat:feat@mgr")
        self.assertRegex(notice, r"Gate: \d+ s for the landing push, \d+ s in all after 1 lost race\.")
        passed = {t for t, v in self.gate_log() if v == "pass"}
        self.assertIn(self.out(self.origin, "rev-parse", "agents^{tree}"), passed)

    def test_a_retry_after_a_lost_race_takes_in_candidates_pushed_during_the_gate(self) -> None:
        """§3.4: a looping batch never starves a branch pushed while it gates.

        The interloper moves ``agents`` during the first gate. A branch pushed
        during that gate joins the retry, in arrival order, and ``batch_max``
        still bounds the batch: of two late branches only one fits.
        """

        first = self.push(self.session("first"), ("first.rs", "fn first\n"))
        late = self.session("late")
        later = self.session("later")
        other = self.clone(self.origin, "interloper")
        interloper = self.write_commit(other, {"NOTES.md": "direct push\n"}, "direct")
        self.run_git(other, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/interloper")
        (self.origin / "move-to").write_text(interloper)
        self.interlopers.add(interloper)
        q = self.make_queue(batch_max=2)
        gate_push = q.gate_push
        pushed: list[str] = []

        def push_during_the_first_gate(base: str, tip: str, *rest):
            if not pushed:
                pushed.append(self.push(late, ("late.rs", "fn late\n")))
                time.sleep(1.1)  # a later arrival
                pushed.append(self.push(later, ("later.rs", "fn later\n")))
            return gate_push(base, tip, *rest)

        q.gate_push = push_during_the_first_gate
        self.assertTrue(q.step())
        self.assertEqual(q.metrics["landing_lost_races_total"], 1)
        self.assertEqual(self.landed_snapshots(self.base), [first, pushed[0]], "the retry took in the first late branch")
        self.assertEqual(self.out(self.origin, "rev-parse", f"{self.agents()}~2"), interloper)
        self.assertEveryTipGated()
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base)[-1], pushed[1], "the second lands in the next round")

    # -- the hold (§3.9) --------------------------------------------------------

    def holds_now(self) -> list[str]:
        listed = self.out(self.origin, "for-each-ref", "--format=%(refname)", "refs/landing/hold/")
        return listed.split()

    def hold_samples(self) -> list[tuple[str, float, list[str]]]:
        path = self.control / "holds.log"
        rows = []
        for line in path.read_text().splitlines() if path.exists() else []:
            kind, at, instance, *refs = line.split()
            rows.append((kind, float(at), instance, refs))
        return rows

    def test_the_queue_holds_agents_while_it_gates_and_releases_however_the_push_ends(self) -> None:
        sha = self.push(self.session("feat"), ("feature.rs", "fn feature\n"))
        red = self.push(self.session("red"), ("bad.rs", "LINT\n"))
        q = self.make_queue(batch_max=1)
        q.state["seen"] = {"feat": {"sha": sha, "first_seen": 1}, "red": {"sha": red, "first_seen": 2}}
        before = time.time()
        q.step()  # lands feat
        q.step()  # red bounces
        self.assertEqual(self.holds_now(), [], "released after a landing and after a red")
        starts = [row for row in self.hold_samples() if row[0] == "start"]
        self.assertEqual(len(starts), 2)
        for _, at, instance, refs in starts:
            self.assertEqual(instance, "q", "the queue's push names its instance, so its own hold passes")
            self.assertEqual(len(refs), 1, refs)
            name = refs[0].removeprefix("refs/landing/hold/q/")
            started, expires = (int(x) for x in name.split("-"))
            self.assertLessEqual(before - 1, started)
            self.assertGreater(expires, at, "the hold was live while the gate ran")
            self.assertLessEqual(expires - at, 180 + 1, "a hold expires within 3 minutes unless renewed")
        self.assertEqual(q.metrics["landing_holds_total"], 2)
        self.assertEqual(q.metrics["landing_hold_active"], 0)

    def test_a_hold_is_released_after_a_lost_race(self) -> None:
        self.push(self.session("feat"), ("feature.rs", "fn feature\n"))
        other = self.clone(self.origin, "interloper")
        interloper = self.write_commit(other, {"NOTES.md": "direct\n"}, "direct")
        self.run_git(other, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/interloper")
        (self.origin / "move-to").write_text(interloper)
        self.interlopers.add(interloper)
        q = self.make_queue()
        q.step()
        self.assertEqual(q.metrics["landing_lost_races_total"], 1)
        self.assertEqual(self.holds_now(), [])
        self.assertEqual(q.metrics["landing_holds_total"], 2, "one hold per gate run")

    def scripted_time(self) -> ScriptedTime:
        """Puts the queue on a :class:`ScriptedTime` until the test ends."""

        scripted = ScriptedTime(self.control, self.holds_now)
        patcher = mock.patch.object(lq, "time", scripted)
        patcher.start()
        self.addCleanup(patcher.stop)
        return scripted

    def assertHeldUntil(self, cap: float, q: lq.Queue, samples: list[tuple[float, list[str]]], began: float) -> None:
        """One live hold at every pass before ``cap`` seconds, none that counts after; ``began`` is the gate's start.

        The queue notices the cap at its next renewal. Until then the ref may
        still be there, but it has lapsed, so the hook lets everyone push.
        """

        self.assertTrue(samples, "the gate began")
        self.assertGreater(samples[-1][0], cap + q.c.hold_renew_seconds, "the gate ran past the cap")
        for elapsed, refs in samples:
            if elapsed >= cap + q.c.hold_renew_seconds:
                self.assertEqual(refs, [], f"released at the cap, but there {elapsed:.0f} s into the gate")
            if elapsed >= cap:
                continue  # any ref left was checked before the cap: it lapses by then
            self.assertEqual(len(refs), 1, f"one hold {elapsed:.0f} s into the gate: {refs}")
            expires = int(refs[0].rsplit("-", 1)[1])
            self.assertGreaterEqual(expires, int(began + elapsed), f"the hold lapsed {elapsed:.0f} s into the gate: not renewed")
            self.assertLessEqual(expires, began + min(elapsed + q.c.hold_ttl_seconds, cap), "a hold lapses within its lifetime, and by the cap")

    def hold_starts(self, samples: list[tuple[float, list[str]]]) -> set[int]:
        return {int(ref.rsplit("/", 1)[1].split("-")[0]) for _, refs in samples for ref in refs}

    def test_a_long_gate_renews_its_hold_until_the_cap_then_the_gap_holds_off_the_next(self) -> None:
        clock = self.scripted_time()
        sha = self.push(self.session("slow"), ("slow.rs", "fn slow\n"))
        q = self.make_queue(gate_timeout=4 * 3600)
        clock.start_gate(q, q.c.hold_cap_seconds + 120)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        self.assertHeldUntil(q.c.hold_cap_seconds, q, clock.samples, clock.began)
        self.assertEqual(self.hold_starts(clock.samples), {int(clock.began)}, "a renewal keeps the start, so the cap counts from it")
        self.assertEqual(q.metrics["landing_hold_capped_total"], 1)
        # The next gate, inside the gap, runs without a hold.
        nxt = self.push(self.session("next"), ("next.rs", "fn next\n"))
        clock.start_gate(q, 60)
        q.step()
        self.assertIn(nxt, self.landed_snapshots(self.base))
        self.assertTrue(clock.samples)
        self.assertEqual([refs for _, refs in clock.samples if refs], [], "no hold within the gap after a capped hold")
        self.assertEqual(q.metrics["landing_holds_total"], 1)

    def test_a_restarted_queue_deletes_its_own_leftover_holds_only(self) -> None:
        base = self.agents()
        mine, theirs = "refs/landing/hold/q/100-200", "refs/landing/hold/other/100-200"
        self.run_git(self.origin, "update-ref", mine, base)
        self.run_git(self.origin, "update-ref", theirs, base)
        q = self.make_queue()
        q.recover()
        self.assertEqual(len(self.holds_now()), 2, "recovery runs before the lease: it deletes no hold")
        q.step()  # the lease holder's first round
        self.assertEqual(self.holds_now(), [theirs])

    def test_back_to_back_gates_share_one_cap(self) -> None:
        """Holds less than a gap apart are one streak: the cap bounds a busy queue too."""

        clock = self.scripted_time()
        q = self.make_queue(gate_timeout=4 * 3600)
        streak_began = clock.now
        self.push(self.session("one"), ("one.rs", "fn one\n"))
        clock.start_gate(q, q.c.hold_cap_seconds - 400)
        q.step()
        self.assertEqual(self.hold_starts(clock.samples), {int(streak_began)})
        self.assertEqual(q.metrics["landing_hold_capped_total"], 0)
        # Less than a gap later the second gate begins, less than a hold's
        # lifetime before the cap counted from the first one's start, and
        # runs past it.
        clock.now += q.c.hold_gap_seconds / 2
        self.push(self.session("two"), ("two.rs", "fn two\n"))
        left = streak_began + q.c.hold_cap_seconds - clock.now
        self.assertTrue(0 < left < q.c.hold_ttl_seconds)
        clock.start_gate(q, left + 120)
        q.step()
        self.assertEqual(self.hold_starts(clock.samples), {int(streak_began)}, "the second gate's hold continues the first one's streak")
        self.assertHeldUntil(left, q, clock.samples, clock.began)
        self.assertEqual(q.metrics["landing_hold_capped_total"], 1, "the streak reached its cap during the second gate")
        self.assertEqual(self.holds_now(), [])

    def test_a_hold_that_cannot_be_pushed_never_stops_the_gate(self) -> None:
        sha = self.push(self.session("feat"), ("feature.rs", "fn feature\n"))
        q = self.make_queue()
        calls = []
        push_env = q.push_env

        def fails_after_the_gate_s_own(*args, **kwargs):
            calls.append(1)
            if len(calls) > 1:  # the gate's push gets its environment; every hold push fails
                raise lq.LandQueueError("token mint failed")
            return push_env(*args, **kwargs)

        q.push_env = fails_after_the_gate_s_own
        self.assertTrue(q.step())
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        self.assertEqual(q.metrics["landing_holds_total"], 0)
        self.assertEqual(self.holds_now(), [])

    def run_once_from_the_command_line(self, *flags: str) -> str:
        """One ``run --once`` round through ``main``, as the unit starts the queue; returns its metrics.

        Only the options a test fixture needs are passed (no lease, no lock
        records, no notices, no RunQuota lease for the gate (it would ask the
        host's own daemon; GateLeaseTests use a private one), its own state
        and metrics paths); the hold is left to the command line's defaults
        and ``flags``.
        """

        checkout, store = self.gated_checkout("cli")
        metrics = self.tmp / "cli.prom"
        argv = [
            "run", "--checkout", str(checkout), "--store", str(store), "--once",
            "--no-lease", "--no-lock-records", "--no-gate-lease", "--ah", "", "--notify", "", "--remote-notify", "",
            "--state-dir", str(self.tmp / "cli-state"), "--metrics", str(metrics), *flags,
        ]
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(lq.main(argv), 0)
        return metrics.read_text()

    def test_without_no_hold_the_command_line_still_holds_agents_while_it_gates(self) -> None:
        """agent-harbor's unit passes no ``--no-hold``: its queue holds exactly as before."""

        sha = self.push(self.session("feat"), ("feature.rs", "fn feature\n"))
        metrics = self.run_once_from_the_command_line()
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        starts = [refs for kind, _, _, refs in self.hold_samples() if kind == "start"]
        self.assertEqual(len(starts), 1)
        self.assertEqual(len(starts[0]), 1, "a hold was on the remote while the gate ran")
        self.assertTrue(starts[0][0].startswith(lq.HOLD_PREFIX), starts)
        self.assertIn("landing_holds_total 1", metrics)
        self.assertEqual(self.holds_now(), [], "and released after the landing")
        self.assertEveryTipGated()

    def test_no_hold_gates_without_pushing_any_hold_ref(self) -> None:
        sha = self.push(self.session("feat"), ("feature.rs", "fn feature\n"))
        metrics = self.run_once_from_the_command_line("--no-hold")
        self.assertEqual([verdict for _, verdict in self.gate_log()], ["pass"], "the gate ran")
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        starts = [refs for kind, _, _, refs in self.hold_samples() if kind == "start"]
        self.assertEqual(starts, [[]], "no hold was on the remote while the gate ran")
        self.assertIn("landing_holds_total 0", metrics)
        self.assertEqual(self.holds_now(), [])
        self.assertEveryTipGated()

    # -- lease (§4) -----------------------------------------------------------

    def test_the_lease_keeps_a_second_instance_standing_by_until_it_goes_stale(self) -> None:
        clock = [1000.0]
        q1 = self.make_queue("q1", use_lease=True, clock=lambda: clock[0])
        q2 = self.make_queue("q2", use_lease=True, clock=lambda: clock[0])
        self.assertTrue(q1.acquire_lease())
        self.assertFalse(q2.acquire_lease())
        clock[0] += 60
        self.assertTrue(q1.acquire_lease(), "the holder keeps it (no round trip yet)")
        clock[0] += q1.c.lease_renew_seconds
        self.assertTrue(q1.acquire_lease(), "the holder renews")
        self.assertFalse(q2.acquire_lease())
        clock[0] += q2.c.lease_stale_seconds + 1
        self.assertTrue(q2.acquire_lease(), "a stale lease is taken over")
        self.assertEqual(q2.metrics["landing_lease_reclaims_total"], 1)
        clock[0] += q1.c.lease_renew_seconds
        self.assertFalse(q1.acquire_lease(), "the old holder lost it")

    def test_a_lease_whose_holder_died_on_this_host_is_taken_over_at_once(self) -> None:
        """A restart need not wait out the heartbeat: the predecessor's pid is gone (fm-mgr, 2026-11-17)."""

        host = socket.gethostname()
        finished = subprocess.run([sys.executable, "-c", "import os; print(os.getpid())"], capture_output=True, text=True)
        dead = int(finished.stdout)
        clock = [1000.0]
        for i, (holder, taken) in enumerate((
            (f"{host}:{dead}", True),  # died: taken over at once
            (f"{host}:{os.getpid()}", False),  # alive and running land_queue (this test's own process)
            (f"elsewhere.example:{dead}", False),  # another host: only the heartbeat can tell
        )):
            with self.subTest(holder=holder):
                held = self.make_queue(f"held-{i}", use_lease=True, clock=lambda: clock[0], instance=holder)
                self.assertTrue(held.acquire_lease())
                q = self.make_queue(f"new-{i}", use_lease=True, clock=lambda: clock[0], instance=f"{host}:1")
                clock[0] += 60  # the heartbeat is fresh
                self.assertEqual(q.acquire_lease(), taken)
                self.assertEqual(q.metrics["landing_lease_reclaims_total"], int(taken))
                clock[0] += q.c.lease_stale_seconds + 1  # let the next case start from a stale lease

    def test_a_failed_lease_push_is_not_logged_as_another_holder(self) -> None:
        """A lease push that fails says so; only a live other holder is "another instance" (hand-off, 07:21 on bare-004)."""

        lines: list[str] = []
        q = self.make_queue("q", use_lease=True)
        q.log = lines.append
        subprocess.run(["git", "-C", str(q.c.store), "remote", "set-url", "--push", "origin", str(self.tmp / "no-such-store")],
                       check=True, capture_output=True)
        self.assertFalse(q.step())
        self.assertTrue(any("could not push the lease" in line for line in lines), lines)
        self.assertFalse(any("another queue instance" in line for line in lines), lines)

        lines.clear()
        holder = self.make_queue("holder", use_lease=True, instance="elsewhere.example:42")
        self.assertTrue(holder.acquire_lease())
        other = self.make_queue("other", use_lease=True)
        other.log = lines.append
        self.assertFalse(other.step())
        self.assertIn("another queue instance (elsewhere.example:42) holds the lease; standing by", lines)

    # -- status: the queue's own health (§4) ------------------------------------

    def status(self) -> str:
        """What ``just land-status`` (no ``--branch``) prints, read from a manager's clone of the store."""

        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(lq.main(["status", "--store", str(self.manager_store.path)]), 0)
        return out.getvalue()

    def test_status_without_a_branch_reports_the_queue_s_own_health(self) -> None:
        """Gate host, unit and its level, running since, depth and last landing (agent-upgrades, 2026-11-17).

        A system-level ``systemctl is-active`` on the gate host said ``inactive``
        while the queue ran as a user unit; the status names the level.
        """

        self.push(self.session("one"), ("one.rs", "fn one\n"))
        q = self.make_queue("q", use_lease=True, instance="gate-host:4242",
                            service_unit=("agent-harbor-land-queue.service", "user"))
        self.assertTrue(q.step())
        first = self.status()
        health = first.splitlines()[0]
        self.assertIn("gate host gate-host (pid 4242)", health)
        self.assertIn("user unit agent-harbor-land-queue.service (systemctl --user status agent-harbor-land-queue.service)", health)
        self.assertIn("running since ", health)
        self.assertRegex(first, r"\n  depth 1 ready candidate\(s\) measured at \d{4}-", "the depth collect measured is published at once, with when")
        self.assertIn("last landing: one@", first)
        self.assertIn("one [active]", first, "the branches are still listed")

        self.assertFalse(q.step())
        self.assertRegex(self.status(), r"\n  depth 0 ready", "a changed depth is published again")

    def test_a_queue_that_cannot_republish_its_lease_stands_by_instead_of_landing(self) -> None:
        """Publishing the measured depth renews the lease; losing it there stops the round (§4)."""

        sha = self.push(self.session("one"), ("one.rs", "fn one\n"))
        q = self.make_queue("q", use_lease=True)
        real = q.acquire_lease
        calls: list[int] = []

        def first_only() -> bool:
            calls.append(1)
            return real() if len(calls) == 1 else False

        q.acquire_lease = first_only
        self.assertFalse(q.step())
        self.assertEqual(len(calls), 2, "the depth changed, so the lease was renewed after collect")
        self.assertEqual(self.landed_snapshots(self.base), [], f"{sha[:12]} must not land without the lease")

    def test_status_says_when_no_queue_holds_the_lease_or_its_heartbeat_is_stale(self) -> None:
        self.assertIn("no queue instance holds the lease", self.status().splitlines()[0])

        clock = [time.time() - 3600]
        q = self.make_queue("q", use_lease=True, clock=lambda: clock[0], service_unit=None)
        self.assertTrue(q.acquire_lease())
        health = self.status().splitlines()[0]
        self.assertIn("not running under a systemd unit", health)
        self.assertIn("heartbeat 60 min ago: STALE", health)

    def test_a_lease_with_unreadable_fields_still_reports_the_rest(self) -> None:
        """``status`` must not fail on a lease another version wrote (review, 2026-11-17)."""

        store = self.manager_store.path
        tree = lq.git(store, "mktree", input_text="").stdout.strip()
        message = "landing queue lease\n\nholder=gate-host:7\nheartbeat=not-a-number\nstarted=\ndepth=3\n"
        commit = lq.git(store, "commit-tree", tree, "-m", message, env={**os.environ, **lq._bot_identity()}).stdout.strip()
        lq.git(store, "push", "-q", "--no-verify", "origin", f"{commit}:refs/landing/{lq.REPO}/lease")
        health = self.status().splitlines()
        self.assertIn("gate host gate-host (pid 7)", health[0])
        self.assertIn("heartbeat unknown", health[0])
        self.assertNotIn("running since", health[0])
        self.assertTrue(any(line.startswith("  depth 3 ready") for line in health), health)

    def test_the_service_unit_and_its_level_are_read_from_the_cgroup(self) -> None:
        cases = {
            "0::/user.slice/user-1004.slice/user@1004.service/app.slice/agent-harbor-land-queue.service\n":
                ("agent-harbor-land-queue.service", "user"),
            "0::/system.slice/agent-harbor-land-queue.service\n": ("agent-harbor-land-queue.service", "system"),
            "0::/user.slice/user-1004.slice/session-3.scope\n": None,
            # A unit that delegates its cgroup runs in a sub-cgroup of it.
            "0::/user.slice/user-1004.slice/user@1004.service/app.slice/agent-harbor-land-queue.service/payload\n":
                ("agent-harbor-land-queue.service", "user"),
            # cgroup v1: no unified line; systemd's own hierarchy names the unit.
            "12:pids:/user.slice\n1:name=systemd:/user.slice/user-1004.slice/user@1004.service/agent-harbor-land-queue.service\n":
                ("agent-harbor-land-queue.service", "user"),
            "": None,
        }
        for text, expected in cases.items():
            with self.subTest(cgroup=text):
                self.assertEqual(lq.service_unit_of(text), expected)

    def test_a_queue_that_stops_releases_its_lease(self) -> None:
        """A clean stop (SIGTERM ends ``run``) hands the lease over at once (§4)."""

        q1 = self.make_queue("q1", use_lease=True)
        q1.run(once=True)
        self.assertEqual(self.out(self.store_remote(), "for-each-ref", "--format=%(refname)", "refs/landing/"), "",
                         "the lease ref is gone")
        q2 = self.make_queue("q2", use_lease=True)
        self.assertTrue(q2.acquire_lease())
        self.assertEqual(q2.metrics["landing_lease_reclaims_total"], 0, "nothing to reclaim")

    def test_counters_survive_a_restart(self) -> None:
        """``*_total`` metrics are cumulative across restarts (§4): they live in the state file."""

        self.push(self.session("one"), ("one.rs", "fn one\n"))
        q = self.make_queue(state_dir=self.tmp / "state")
        q.step()
        self.assertEqual(q.metrics["landing_landed_total"], 1)
        restarted = self.make_queue("q-restarted", state_dir=self.tmp / "state")
        self.assertEqual(restarted.metrics["landing_landed_total"], 1)
        self.assertEqual(restarted.metrics["landing_gate_runs_total"], 1)
        self.assertEqual(restarted.metrics["landing_hold_active"], 0, "a gauge is not carried over")
        self.push(self.session("two"), ("two.rs", "fn two\n"))
        restarted.step()
        self.assertEqual(restarted.metrics["landing_landed_total"], 2)
        self.assertIn("landing_landed_total 2", (self.tmp / "q-restarted.prom").read_text())

    # -- bounces (§2, §3.2, §5) -----------------------------------------------

    def test_a_conflict_with_the_target_bounces_naming_the_paths_and_messages_the_session(self) -> None:
        b = self.session("b")
        a = self.session("a")
        self.push(a, ("README.md", "from a\n"))
        q = self.make_queue(remote_notify=None)
        q.step()
        landed = self.agents()
        self.assertNotEqual(landed, self.base)
        bsha = self.push(b, ("README.md", "from b\n"))  # still on the old base
        q.step()
        record = self.bounce("b", bsha)
        self.assertEqual(record["reason"], lq.CONFLICT)
        self.assertIn("README.md", record["detail"])
        self.assertEqual(record["tried_against"], landed, "the tip it conflicts with")
        self.assertIn("host-b:b@mgr landing queue: b @", self.messages.read_text())
        self.assertEveryTipGated()

    def test_a_conflict_only_with_a_batch_mate_waits_for_the_next_batch(self) -> None:
        """2026-11-24: hub-perf-quick@1ee88d7ed386 was bounced for a conflict
        "against" 07a39e882aae, onto which it merges cleanly: it conflicted
        with a candidate merged before it in the same batch. Its driver could
        not reproduce the conflict by merging agents."""

        a = self.session("a")
        b = self.session("b")
        self.push(a, ("README.md", "from a\n"))
        bsha = self.push(b, ("README.md", "from b\n"))
        q = self.make_queue()
        logged: list[str] = []
        q.log = logged.append
        q.state["seen"] = {"a": {"sha": self.out(a, "rev-parse", "HEAD"), "first_seen": 1}, "b": {"sha": bsha, "first_seen": 2}}
        q.step()
        self.assertIsNone(self.bounce("b", bsha), "b merges cleanly onto the target it was tried against")
        self.assertEqual(len(self.landed_snapshots(self.base)), 1, "a landed alone")
        self.assertEqual(q.metrics["landing_deferred_total"], 1)
        self.assertTrue(any("waits for the next batch" in line for line in logged), logged)
        self.assertEqual(self.sent("host-b:b@mgr"), [], "nothing to tell b yet")
        landed = self.agents()
        q.step()
        record = self.bounce("b", bsha)
        self.assertEqual(record["reason"], lq.CONFLICT, "now it conflicts with the target itself")
        self.assertEqual(record["tried_against"], landed)
        self.assertIn("README.md", record["detail"])
        self.assertEveryTipGated()

    def test_a_candidate_that_waited_lands_when_its_batch_mate_does_not(self) -> None:
        a = self.session("a")
        b = self.session("b")
        asha = self.push(a, ("README.md", "LINT from a\n"))
        bsha = self.push(b, ("README.md", "from b\n"))
        q = self.make_queue()
        q.state["seen"] = {"a": {"sha": asha, "first_seen": 1}, "b": {"sha": bsha, "first_seen": 2}}
        q.step()
        self.assertEqual(self.bounce("a", asha)["reason"], lq.RED)
        self.assertIsNone(self.bounce("b", bsha))
        q.step()
        self.assertIn(bsha, self.landed_snapshots(self.base), "b lands once a is out of the way")
        self.assertIsNone(self.bounce("b", bsha))

    def test_R1_a_rewritten_branch_bounces(self) -> None:
        s = self.session("feat")
        first = self.push(s, ("f.rs", "one\n"))
        q = self.make_queue()
        q.step()
        self.run_git(s, "reset", "-q", "--hard", self.base)
        rewritten = self.write_commit(s, {"f.rs": "two\n"}, "rewritten")
        self.run_git(s, "push", "-q", "--force", "--no-verify", "origin", "HEAD:refs/heads/feat")
        self.review("feat", rewritten)
        q.step()
        self.assertEqual(self.bounce("feat", rewritten)["reason"], lq.R1)
        self.assertEqual(self.landed_snapshots(self.base), [first])

    def test_R2_a_next_snapshot_must_contain_the_landing_merge(self) -> None:
        s = self.session("feat")
        self.push(s, ("f.rs", "one\n"))
        q = self.make_queue()
        q.step()
        stale = self.push(s, ("g.rs", "two\n"))
        q.step()
        self.assertEqual(self.bounce("feat", stale)["reason"], lq.R2)
        self.run_git(s, "pull", "-q", "--no-rebase", "--no-edit", "origin", "agents")
        fixed = self.out(s, "rev-parse", "HEAD")
        self.run_git(s, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/feat")
        self.review("feat", fixed)
        q.step()
        self.assertIn(fixed, self.landed_snapshots(self.base))
        self.assertEveryTipGated()

    def test_R3_a_first_landing_needs_a_recent_base(self) -> None:
        # The branch's newest agents commit is the seed; the queue's clock is
        # 25 h ahead, so the seed is older than the 24 h `max_staleness`.
        sha = self.push(self.session("feat"), ("f.rs", "x\n"))
        q = self.make_queue(clock=lambda: time.time() + 25 * 3600)
        q.step()
        self.assertEqual(self.bounce("feat", sha)["reason"], lq.R3)
        self.assertEqual(self.agents(), self.base)

    # -- migration order (issue 2026-11-30, back-dated migration) -----------

    MIGRATIONS = ("db/migrations", "db/migrations/postgres")

    def land_on_agents(self, files: dict[str, str | None], message: str) -> str:
        """Commits ``files`` straight onto ``agents``, as an earlier landing would have."""

        repo = self.clone(self.origin, f"direct-{len(list(self.tmp.glob('direct-*')))}")
        self.write_commit(repo, files, message)
        self.run_git(repo, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/agents")
        return self.agents()

    @classmethod
    def migration(cls, version: str, name: str) -> dict[str, str]:
        """One migration in both directories: up and down, SQLite and postgres."""

        return {f"{d}/{version}_{name}.{kind}.sql": f"-- {name} {kind}\n" for d in cls.MIGRATIONS for kind in ("up", "down")}

    def test_a_migration_dated_before_one_agents_already_has_bounces(self) -> None:
        # The 2026-11-30 case: the branch wrote its migration on 11-28, when
        # it was the newest; meanwhile agents landed one dated 11-29.
        self.land_on_agents(self.migration("20261127000300", "older"), "an older migration")
        s = self.session("m9g")
        base = self.land_on_agents(self.migration("20261129000100", "session_responsibilities"), "the 11-29 migration")
        sha = self.push(s, *self.migration("20261128000300", "task_request_extensions_key").items())
        q = self.make_queue(migration_dirs=self.MIGRATIONS)
        q.step()
        record = self.bounce("m9g", sha)
        self.assertIsNotNone(record, "a back-dated migration must not land")
        self.assertEqual(record["reason"], lq.MIGRATION_ORDER)
        self.assertEqual(self.agents(), base, "nothing landed, and nothing was gated")
        self.assertIn("20261128000300", record["detail"])
        self.assertIn("rename the migration to a version after 20261129000100", record["detail"])
        for d in self.MIGRATIONS:
            self.assertIn(d, record["detail"], "each directory the version is back-dated in is named")
        # The owner reads what to do in the one line itself, not only in the file it names.
        [call] = [c for c in self.fleet_calls() if c[1] == "m9g@mgr"]
        self.assertIn("rename the migration to a version after 20261129000100", call[2])
        self.assertNotIn("\n", call[2])

    def test_a_migration_with_the_same_version_as_the_newest_bounces(self) -> None:
        s = self.session("same")
        self.land_on_agents(self.migration("20261129000100", "first"), "landed first")
        sha = self.push(s, *self.migration("20261129000100", "second").items())
        self.make_queue(migration_dirs=self.MIGRATIONS).step()
        record = self.bounce("same", sha)
        self.assertEqual(record["reason"], lq.MIGRATION_ORDER, "not greater is back-dated too")
        self.assertIn("a version after 20261129000100", record["detail"])

    def test_a_migration_after_the_newest_lands(self) -> None:
        s = self.session("fwd")
        self.land_on_agents({**self.migration("20261129000100", "first"), f"{self.MIGRATIONS[0]}/README.md": "notes\n"}, "landed first")
        sha = self.push(s, *self.migration("20261130000100", "next").items(), (f"{self.MIGRATIONS[0]}/notes.txt", "x\n"))
        self.make_queue(migration_dirs=self.MIGRATIONS).step()
        self.assertIsNone(self.bounce("fwd", sha))
        self.assertEqual(self.landed_snapshots(self.base), [sha])

    def test_migrations_already_on_agents_and_edited_ones_are_not_new(self) -> None:
        # A branch that merged agents back carries its migrations, and may
        # edit one's comments (allowed by Database-Migrations.md rule 1):
        # neither adds a migration.
        old = self.migration("20261120000100", "old")
        self.land_on_agents({**old, **self.migration("20261129000100", "newest")}, "migrations on agents")
        s = self.session("edit")
        path = next(iter(old))
        sha = self.push(s, (path, "-- reworded comment\n"))
        self.make_queue(migration_dirs=self.MIGRATIONS).step()
        self.assertIsNone(self.bounce("edit", sha))
        self.assertEqual(self.landed_snapshots(self.base), [sha])

    def test_the_first_migration_of_a_directory_lands(self) -> None:
        sha = self.push(self.session("first"), *self.migration("20260101000100", "genesis").items())
        self.make_queue(migration_dirs=self.MIGRATIONS).step()
        self.assertIsNone(self.bounce("first", sha))
        self.assertEqual(self.landed_snapshots(self.base), [sha])

    def test_an_instance_without_migration_dirs_does_not_check(self) -> None:
        s = self.session("other")
        self.land_on_agents(self.migration("20261129000100", "first"), "landed first")
        sha = self.push(s, *self.migration("20261128000300", "back").items())
        self.make_queue().step()  # Config's default: no directories
        self.assertIsNone(self.bounce("other", sha))
        self.assertEqual(self.landed_snapshots(self.base), [sha])

    def test_only_agent_harbor_checks_its_migration_directories_by_default(self) -> None:
        self.assertEqual(lq.migration_dirs_for("agent-harbor", None), lq.AGENT_HARBOR_MIGRATION_DIRS)
        self.assertEqual(lq.AGENT_HARBOR_MIGRATION_DIRS, ("crates/ah-local-db/migrations", "crates/ah-local-db/migrations/postgres"))
        self.assertEqual(lq.migration_dirs_for("codetracer", None), ())
        self.assertEqual(lq.migration_dirs_for("codetracer", ["db/m"]), ("db/m",))
        self.assertEqual(lq.migration_dirs_for("agent-harbor", [""]), (), "--migration-dir '' turns the check off")
        for d in lq.AGENT_HARBOR_MIGRATION_DIRS:
            self.assertTrue((ROOT / d).is_dir(), f"{d} is where agent-harbor's migrations are")

    def test_an_unpublished_submodule_pin_bounces(self) -> None:
        sub = self.tmp / "sub.git"
        self.run_git(self.tmp, "init", "-q", "--bare", "-b", "main", str(sub))
        subseed = self.tmp / "subseed"
        subseed.mkdir()
        self.run_git(subseed, "init", "-q", "-b", "main")
        self.write_commit(subseed, {"lib.rs": "sub\n"}, "sub")
        self.run_git(subseed, "push", "-q", str(sub), "main")
        adder = self.clone(self.origin, "adder")
        self.run_git(adder, "-c", "protocol.file.allow=always", "submodule", "add", "-q", str(sub), "platform")
        self.run_git(adder, "commit", "-q", "-m", "add platform")
        self.run_git(adder, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/agents")
        base = self.agents()
        s = self.session("pin")
        self.run_git(s, "-c", "protocol.file.allow=always", "submodule", "update", "-q", "--init")
        local = self.write_commit(s / "platform", {"lib.rs": "unpushed\n"}, "local only")
        self.run_git(s, "add", "platform")
        self.run_git(s, "commit", "-q", "-m", "bump platform to an unpublished commit")
        sha = self.out(s, "rev-parse", "HEAD")
        self.run_git(s, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/pin")
        self.review("pin", sha)
        q = self.make_queue()
        q.step()
        record = self.bounce("pin", sha)
        self.assertEqual(record["reason"], lq.UNPUBLISHED_PIN, record)
        self.assertEqual(self.agents(), base)
        self.assertTrue(local)

    # -- red (§3.5) -------------------------------------------------------------

    def test_a_red_batch_bounces_the_candidate_its_diagnostics_name_and_lands_the_rest(self) -> None:
        good = self.push(self.session("good"), ("good.rs", "fn good\n"))
        bad = self.push(self.session("bad"), ("bad.rs", "LINT\n"))
        q = self.make_queue()
        q.state["seen"] = {"good": {"sha": good, "first_seen": 1}, "bad": {"sha": bad, "first_seen": 2}}
        q.step()
        record = self.bounce("bad", bad)
        self.assertEqual(record["reason"], lq.RED)
        self.assertIn("--> bad.rs:1:1", record["detail"])
        self.assertEqual(self.landed_snapshots(self.base), [good])
        self.assertEqual([v for _, v in self.gate_log()], ["fail", "pass"])
        self.assertEveryTipGated()

    def test_an_interaction_failure_lands_the_batch_one_candidate_at_a_time(self) -> None:
        a = self.push(self.session("a"), ("a.flag", "a\n"))
        b = self.push(self.session("b"), ("b.flag", "b\n"))
        q = self.make_queue()
        q.state["seen"] = {"a": {"sha": a, "first_seen": 1}, "b": {"sha": b, "first_seen": 2}}
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [a], "the first in arrival order lands")
        self.assertEqual(self.bounce("b", b)["reason"], lq.RED)
        self.assertIn("core.rs", self.bounce("b", b)["detail"])
        self.assertEqual([v for _, v in self.gate_log()], ["fail", "pass", "fail"])
        self.assertEveryTipGated()

    def test_reds_naming_no_candidate_file_twice_suspect_the_gate_and_stop_bouncing(self) -> None:
        one = self.push(self.session("one"), ("one.rs", "NOLOC\n"))
        q = self.make_queue()
        q.step()
        self.assertEqual(self.bounce("one", one)["reason"], lq.RED)
        two = self.push(self.session("two"), ("two.rs", "NOLOC\n"))
        q.step()
        self.assertIsNone(self.bounce("two", two), "the second unexplained red is not bounced")
        self.assertEqual(q.suspect, 2)
        gates = len(self.gate_log())
        self.assertFalse(q.step(), "a suspected gate pauses landing")
        self.assertEqual(len(self.gate_log()), gates, "no gate run while paused")
        self.assertIn("landing_gate_suspect 2", (self.tmp / "q.prom").read_text())

    # -- a notice the session certainly missed goes to its manager (§5.1) -------

    def test_a_notice_the_session_certainly_missed_is_copied_to_its_manager(self) -> None:
        """2026-11-24: the bounce of m12c-account-stories@b402967cb24e went to a
        registered handle the hub did not know (404); its driver never heard."""

        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "unknown").write_text("host-one:one@mgr")
        (self.control / "fleet-down").write_text("")
        bad = self.push(repo, ("bad.rs", "LINT\n"))
        self.make_queue().step()
        self.assertEqual(self.bounce("one", bad)["reason"], lq.RED)
        self.assertEqual(len(self.sent("host-one:one@mgr")), 1, "the session is tried first")
        [copy] = self.sent("host-boss:boss")
        self.assertIn("host-one:one@mgr", copy.splitlines()[0], "the copy says whose notice it is")
        self.assertIn(f"one @ {bad[:12]} did not land", copy)

    def test_a_notice_its_window_took_is_not_copied_to_the_manager(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "unknown").write_text("host-one:one@mgr")
        self.push(repo, ("one.rs", "x\n"))
        self.make_queue().step()
        self.assertEqual(len(self.fleet_calls()), 1)
        self.assertEqual(self.sent("host-boss:boss"), [], "fleet-campaign delivered it")

    def test_a_landing_notice_the_session_missed_is_copied_too(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "unknown").write_text("host-one:one@mgr")
        (self.control / "fleet-down").write_text("")
        self.push(repo, ("one.rs", "x\n"))
        self.make_queue().step()
        [copy] = self.sent("host-boss:boss")
        self.assertIn("landed", copy.lower())

    def test_a_notice_that_may_have_arrived_is_not_copied(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        (self.control / "conflict").write_text("host-one:one@mgr")
        (self.control / "fleet-down").write_text("")
        self.push(repo, ("one.rs", "x\n"))
        self.make_queue().step()
        self.assertEqual(self.sent("host-boss:boss"), [], "a 409 may hide a delivery")

    def test_a_delivered_notice_is_not_copied(self) -> None:
        repo = self.session("one", register=False)
        lq.register(self.manager_store, "one", "host-one:one@mgr", "test", manager="host-boss:boss", allow_unbound=True)
        self.push(repo, ("one.rs", "x\n"))
        self.make_queue(remote_notify=None).step()
        self.assertEqual(len(self.sent("host-one:one@mgr")), 1)
        self.assertEqual(self.sent("host-boss:boss"), [])

    # -- register checks the handles with the hub (§1) ---------------------------

    def register_cli(self, *extra: str) -> int:
        ah = self.tmp / "fake-ah"
        if not ah.exists():
            ah.write_text(FAKE_AH.format(control=str(self.control), messages=str(self.messages)))
            ah.chmod(0o755)
        # The branch is not pushed: registered unbound, its tip read from the
        # temporary origin, never from this checkout's remote.
        argv = ["register", "--store", str(self.manager_store.path), "--branch", "reg", "--ah", str(ah),
                "--checkout", str(self.origin), "--remote", str(self.origin), "--allow-unbound", *extra]
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()) as err:
            code = lq.main(argv)
        self.register_said = err.getvalue()
        return code

    def test_a_fresh_clone_is_named_for_its_missing_hook_and_sibling(self) -> None:
        """2026-11-26: roster's b44489f034 was pushed from a fresh clone, which
        has only git's sample hooks, so its push ran no check at all."""

        clone = self.clone(self.origin, "workspace/agent-harbor")
        problems = lq.push_setup_problems(clone)
        self.assertEqual(len(problems), 2, problems)
        self.assertIn(f"repro hooks ensure --vcs {clone}", problems[0])
        self.assertIn("reprobuild-llm-agent-packages", problems[1])

        hook = Path(self.out(clone, "rev-parse", "--path-format=absolute", "--git-path", "hooks/pre-push"))
        hook.write_text("#!/usr/bin/env sh\n# reprobuild hook dispatcher protocol=2\nexit 0\n")
        hook.chmod(0o755)
        (clone.parent / "reprobuild-llm-agent-packages" / ".git").mkdir(parents=True)
        self.assertEqual(lq.push_setup_problems(clone), [])
        (clone / "sub").mkdir()
        self.assertEqual(lq.push_setup_problems(clone / "sub"), [], "any directory of the checkout")
        hook.chmod(0o644)
        self.assertEqual(len(lq.push_setup_problems(clone)), 1, "a hook git will not run is no hook")
        self.assertEqual(lq.push_setup_problems(self.tmp / "workspace"), [], "not a checkout: nothing to say")

    def test_register_from_a_fresh_clone_registers_and_warns(self) -> None:
        clone = self.clone(self.origin, "fresh/agent-harbor")
        with contextlib.chdir(clone):
            self.assertEqual(self.register_cli("--session", "host-one:one@mgr", "--hub", "test-hub"), 0)
        self.assertIsNotNone(self.manager_store.registration("reg"))
        self.assertIn("no managed pre-push hook", self.register_said)
        self.assertIn("repro hooks ensure --vcs", self.register_said)

    def test_register_refuses_a_handle_the_hub_does_not_know(self) -> None:
        (self.control / "unknown").write_text("host-x:x@mgr")
        self.assertNotEqual(self.register_cli("--session", "host-x:x@mgr", "--hub", "test-hub"), 0)
        self.assertIsNone(self.manager_store.registration("reg"))
        self.assertIn("host-x:x@mgr", self.register_said)
        self.assertIn("--unverified", self.register_said, "the refusal names the way past it")

    def fake_tmux(self, *windows: str) -> str:
        tmux = self.tmp / "fake-tmux"
        tmux.write_text("#!/bin/sh\n" + "".join(f"echo '{w}'\n" for w in windows))
        tmux.chmod(0o755)
        return str(tmux)

    def test_register_takes_a_tmux_window_on_its_own_host_the_hub_does_not_know(self) -> None:
        """2026-11-24: hub-perf-quick, mgr-seed-proxy and hub-perf-lead were
        live tmux sessions with no hub session behind them: their handles were
        right, and only a tmux route reaches them."""

        (self.control / "unknown").write_text("*")
        tmux = self.fake_tmux("zsh", "x@mgr")
        self.assertEqual(self.register_cli("--session", "Host-X.lan:x@mgr", "--hub", "test-hub", "--host", "host-x",
                                           "--tmux", tmux), 0)
        self.assertEqual(self.manager_store.registration("reg").session, "Host-X.lan:x@mgr")
        self.assertIn("--remote-notify", self.register_said, "it says which route reaches it")

    def test_register_refuses_an_unknown_handle_with_no_such_window_here(self) -> None:
        (self.control / "unknown").write_text("*")
        tmux = self.fake_tmux("x@other-mgr", "x")
        self.assertNotEqual(self.register_cli("--session", "host-x:x@mgr", "--hub", "test-hub", "--host", "host-x",
                                              "--tmux", tmux), 0, "the window name must match exactly")
        self.assertNotEqual(self.register_cli("--session", "host-y:x@mgr", "--hub", "test-hub", "--host", "host-x",
                                              "--tmux", self.fake_tmux("x@mgr")), 0, "a window on another host is not checked")
        self.assertIsNone(self.manager_store.registration("reg"))

    def test_register_refuses_a_manager_the_hub_does_not_know(self) -> None:
        (self.control / "unknown").write_text("host-boss:boss")
        code = self.register_cli("--session", "host-x:x@mgr", "--manager", "host-boss:boss", "--hub", "test-hub")
        self.assertNotEqual(code, 0)
        self.assertIsNone(self.manager_store.registration("reg"))

    def test_register_records_a_known_handle_and_its_manager(self) -> None:
        code = self.register_cli("--session", "host-x:x@mgr", "--manager", "host-boss:boss", "--hub", "test-hub")
        self.assertEqual(code, 0)
        reg = self.manager_store.registration("reg")
        self.assertEqual((reg.session, reg.manager), ("host-x:x@mgr", "host-boss:boss"))
        shown = [json.loads(line) for line in (self.control / "ah-show.jsonl").read_text().splitlines()]
        self.assertEqual({c["handle"] for c in shown}, {"host-x:x@mgr", "host-boss:boss"})
        self.assertEqual({c["server"] for c in shown}, {"test-hub"})

    def test_register_unverified_skips_the_check(self) -> None:
        (self.control / "unknown").write_text("*")
        self.assertEqual(self.register_cli("--session", "host-x:x@mgr", "--hub", "test-hub", "--unverified"), 0)
        self.assertFalse((self.control / "ah-show.jsonl").exists())
        self.assertIsNotNone(self.manager_store.registration("reg"))

    def test_register_with_an_unreachable_hub_registers_and_warns(self) -> None:
        (self.control / "hub-down").write_text("")
        self.assertEqual(self.register_cli("--session", "host-x:x@mgr", "--hub", "test-hub"), 0)
        self.assertIsNotNone(self.manager_store.registration("reg"))
        self.assertIn("not verified", self.register_said)

    def test_register_with_no_hub_refuses_so_the_check_cannot_be_skipped_by_accident(self) -> None:
        """2026-11-25: hook-installer registered with no --hub, so its handle was
        never checked, and every notice to it 404'd."""

        with mock.patch.dict(os.environ, {"AH_LANDING_HUB": ""}):
            self.assertNotEqual(self.register_cli("--session", "host-x:x@mgr"), 0)
            self.assertIsNone(self.manager_store.registration("reg"))
            self.assertIn("--hub", self.register_said)
            self.assertIn("--unverified", self.register_said, "the refusal names the way past it")
            self.assertEqual(self.register_cli("--session", "host-x:x@mgr", "--unverified"), 0)
        self.assertIsNotNone(self.manager_store.registration("reg"))

    def test_register_reads_the_hub_from_the_environment(self) -> None:
        with mock.patch.dict(os.environ, {"AH_LANDING_HUB": "env-hub"}):
            self.assertEqual(self.register_cli("--session", "host-x:x@mgr"), 0)
        [call] = [json.loads(line) for line in (self.control / "ah-show.jsonl").read_text().splitlines()]
        self.assertEqual(call["server"], "env-hub")

    # -- the queue's own refusals (§3.5) ----------------------------------------

    def test_a_refusal_of_the_queues_own_push_alerts_and_bounces_no_one(self) -> None:
        """nixos-ci-bare-004, 2026-11-19: ``repro check`` refused every queue push
        for its own sibling checkout (committed_lock_sibling_pin_stale) after
        every gate hook passed; the queue read that as twelve reds and bounced
        ux-home for it."""

        (self.control / "refuse-own").write_text(OWN_REFUSAL)
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr", remote_notify=None)
        q.step()
        self.assertIsNone(self.bounce("one", one), "a refusal of the queue's own push bounces no candidate")
        self.assertEqual(self.agents(), self.base)
        self.assertEqual(q.suspect, 0, "nor does it count as a candidate's red")
        self.assertEqual(q.state["queue_error"]["codes"], ["committed_lock_sibling_pin_stale"])
        [alert] = self.sent("ops-host:ops@mgr")
        alert = self.full_notice(alert)
        self.assertIn("committed_lock_sibling_pin_stale", alert)
        self.assertIn("repro lock refresh", alert, "the alert carries the check's own remedy")
        self.assertIn("landing_queue_errors_total 1", (self.tmp / "q.prom").read_text())
        gates = len(self.gate_log())
        self.assertFalse(q.step(), "the queue pauses after its own error")
        self.assertEqual(len(self.gate_log()), gates)

        q.suspect_until = 0.0  # the pause is over; the same error again
        q.step()
        self.assertIsNone(self.bounce("one", one))
        self.assertEqual(len(self.sent("ops-host:ops@mgr")), 1, "the same error is alerted once")

        (self.control / "refuse-own").unlink()
        q.suspect_until = 0.0
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [one], "the candidate lands once the host is fixed")
        self.assertIsNone(q.state.get("queue_error"))
        self.assertEveryTipGated()

    def test_a_hook_contract_refusal_of_the_queues_own_push_bounces_no_one(self) -> None:
        """nixos-ci-bare-004, 2026-11-22: after a reboot the queue's dev shell
        resolved a ``repro`` that does not generate the checkout's installed
        hook; the dispatcher refused every queue push before ``repro check``
        ran, and the queue read 43 reds and stopped landing."""

        (self.control / "refuse-own").write_text(HOOK_CONTRACT_REFUSAL)
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr", remote_notify=None)
        q.step()
        self.assertIsNone(self.bounce("one", one))
        self.assertEqual(q.suspect, 0, "not a candidate's red")
        self.assertEqual(q.state["queue_error"]["codes"], ["hook_contract_mismatch"])
        self.assertEqual(len(self.gate_log()), 1, "only a push the remote rejected is pushed again at once")
        [alert] = self.sent("ops-host:ops@mgr")
        alert = self.full_notice(alert)
        self.assertIn("hooks ensure --vcs", alert, "the alert carries the dispatcher's own remedy")

    def test_a_push_the_remote_rejected_once_is_pushed_again_not_bounced(self) -> None:
        """2026-11-24: GitHub refused the queue's push of a88b843be192 with
        "[remote rejected] (failed)" after every hook passed, while agents
        stayed put; the queue bounced m12c-account-stories as red."""

        (self.origin / "reject").write_text("1")
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr")
        q.step()
        self.assertIsNone(self.bounce("one", one), "a remote rejection is no red")
        self.assertEqual(self.landed_snapshots(self.base), [one], "the same tip is pushed again and lands")
        self.assertEqual(q.metrics["landing_push_rejections_total"], 1)
        self.assertEqual(q.metrics["landing_lost_races_total"], 0)
        self.assertIsNone(q.state.get("queue_error"))
        self.assertEqual(self.sent("ops-host:ops@mgr"), [], "a rejection the retry cured alerts no one")
        self.assertEveryTipGated()

    def test_a_push_github_answers_500_is_pushed_again_after_growing_pauses(self) -> None:
        """2026-11-25T15:47Z: GitHub answered 500 to the push of 77da1ebaaf0c
        and to its one immediate retry 27 s later; the batch was a queue error."""

        (self.origin / "reject").write_text("3")
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr", push_retry_delays=(1.0, 2.0, 4.0, 8.0))
        paused: list[float] = []
        q._pause = lambda seconds, started: paused.append(seconds)
        q.step()
        self.assertEqual(paused, [1.0, 2.0, 4.0], "one pause before each new push, growing")
        self.assertEqual(self.landed_snapshots(self.base), [one])
        self.assertIsNone(self.bounce("one", one))
        self.assertIsNone(q.state.get("queue_error"))
        self.assertEqual(self.sent("ops-host:ops@mgr"), [])

    def test_a_500_in_the_hooks_record_publication_is_pushed_again_not_an_error(self) -> None:
        """The same outage refused c86099edda01: the repro hook's publication of
        its lock record to the record store got the 500 (lock-publish-failure)."""

        (self.control / "refuse-own").write_text(LOCK_PUBLISH_500)
        (self.control / "refuse-own-times").write_text("1")
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr")
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [one])
        self.assertIsNone(q.state.get("queue_error"))
        self.assertEqual(self.sent("ops-host:ops@mgr"), [])

    def test_a_lock_publication_race_is_pushed_again_once_and_lands(self) -> None:
        """2026-12-15T13:33Z, 98cd8c77defb: the repro hook's record was published
        but the fetch after it saw the old tip; the queue filed a queue error and
        paused instead of pushing the same tip again."""

        (self.control / "refuse-own").write_text(LOCK_PUBLISH_RACE)
        (self.control / "refuse-own-times").write_text("1")
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr")
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [one], "the same tip is pushed again and lands")
        self.assertIsNone(self.bounce("one", one))
        self.assertIsNone(q.state.get("queue_error"))
        self.assertEqual(self.sent("ops-host:ops@mgr"), [], "a race the retry cured alerts no one")

    def test_a_second_lock_publication_race_in_one_gate_is_a_queue_error(self) -> None:
        (self.control / "refuse-own").write_text(LOCK_PUBLISH_RACE)
        (self.control / "refuse-own-times").write_text("2")
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr", remote_notify=None)
        q.step()
        self.assertIsNone(self.bounce("one", one), "a race is no candidate's red")
        self.assertEqual(self.agents(), self.base)
        self.assertEqual(len(self.gate_log()), 2, "pushed again once, not more")
        self.assertEqual(q.state["queue_error"]["codes"], ["lock-publish-failure"])

    def test_the_dispatchers_certificates_note_is_no_refusal(self) -> None:
        self.assertEqual(lq.own_refusal(LOCK_PUBLISH_RACE)[0], ["lock-publish-failure"],
                         "the repro check's refusal, not the dispatcher's")
        self.assertTrue(lq.publish_race(LOCK_PUBLISH_RACE))
        self.assertFalse(lq.publish_race(LOCK_PUBLISH_500), "a 500 is no race; it is retried as a server error")
        self.assertFalse(lq.transient_push_failure(["lock-publish-failure"], LOCK_PUBLISH_RACE),
                         "a race is not a server error: it is pushed again once, not on the growing schedule")
        note_only = "repro hooks: certificates: propagated 2 certificate(s)\nerror: failed to push some refs\n"
        self.assertIsNone(lq.own_refusal(note_only), "a note alone is no refusal of the queue's own")
        refused = "repro hooks: cannot start the chained hook .git/hooks/pre-push.repro-local\n" + note_only
        self.assertEqual(lq.own_refusal(refused)[0], ["repro_hooks_refused"], "a real dispatcher refusal still is one")

    def test_a_refusal_with_no_server_error_is_not_pushed_again(self) -> None:
        (self.control / "refuse-own").write_text(OWN_REFUSAL)
        self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr")
        paused: list[float] = []
        q._pause = lambda seconds, started: paused.append(seconds)
        q.step()
        self.assertEqual(paused, [])
        self.assertEqual(q.state["queue_error"]["codes"], ["committed_lock_sibling_pin_stale"])

    def test_agents_moving_during_the_pause_ends_the_retries(self) -> None:
        (self.origin / "reject").write_text("99")
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr")
        other = self.clone(self.origin, "interloper")
        interloper = self.write_commit(other, {"NOTES.md": "direct push\n"}, "direct")
        self.run_git(other, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/interloper")
        self.interlopers.add(interloper)
        # Someone pushes agents during the first pause, while the hold is released.
        pauses: list[float] = []

        def pause(seconds: float, started: float) -> None:
            if not pauses:
                self.run_git(self.origin, "update-ref", "refs/heads/agents", interloper)
            pauses.append(seconds)

        q._pause = pause
        q.step()
        self.assertEqual(q.metrics["landing_lost_races_total"], 1)
        trees = [tree for tree, _ in self.gate_log()]
        self.assertEqual(trees.count(trees[0]), 1, "the tip agents moved past is not pushed again")
        self.assertGreater(len(set(trees)), 1, "the batch is merged again onto the new tip")
        self.assertIsNone(self.bounce("one", one))

    def test_only_server_errors_and_remote_rejections_are_transient(self) -> None:
        self.assertTrue(lq.transient_push_failure(["remote_rejected"], ""))
        self.assertTrue(lq.transient_push_failure(["repro_hooks_refused"], LOCK_PUBLISH_500))
        self.assertTrue(lq.transient_push_failure(["x"], "fatal: unable to access: The requested URL returned error: 502"))
        self.assertFalse(lq.transient_push_failure(["committed_lock_sibling_pin_stale"], OWN_REFUSAL))
        self.assertFalse(lq.transient_push_failure(["hook_contract_mismatch"], HOOK_CONTRACT_REFUSAL))

    def test_a_push_the_remote_keeps_rejecting_is_a_queue_error(self) -> None:
        (self.origin / "reject").write_text("99")
        one = self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr", remote_notify=None)
        q.step()
        self.assertIsNone(self.bounce("one", one))
        self.assertEqual(self.agents(), self.base)
        self.assertEqual(q.suspect, 0)
        self.assertEqual(q.state["queue_error"]["codes"], ["remote_rejected"])
        [alert] = self.sent("ops-host:ops@mgr")
        alert = self.full_notice(alert)
        self.assertIn("[remote rejected]", alert, "the alert names the remote's refusal")

        (self.origin / "reject").write_text("0")
        q.suspect_until = 0.0
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [one], "it lands once the remote accepts again")
        self.assertIsNone(q.state.get("queue_error"))

    def test_a_gate_hook_failure_stays_red_even_beside_an_own_refusal(self) -> None:
        (self.control / "refuse-own").write_text(OWN_REFUSAL)
        bad = self.push(self.session("bad"), ("bad.rs", "LINT\n"))
        q = self.make_queue(alert="ops-host:ops@mgr")
        q.step()
        self.assertEqual(self.bounce("bad", bad)["reason"], lq.RED)
        self.assertIsNone(q.state.get("queue_error"))
        self.assertEqual(self.sent("ops-host:ops@mgr"), [])

    def test_a_queue_error_is_published_with_the_lease_for_land_status(self) -> None:
        (self.control / "refuse-own").write_text(OWN_REFUSAL)
        self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(use_lease=True)
        q.step()
        q.lease_renewed_at = float("-inf")
        self.assertTrue(q.acquire_lease())
        status = "\n".join(lq.queue_health(self.manager_store, time.time()))
        self.assertIn("QUEUE ERROR", status)
        self.assertIn("committed_lock_sibling_pin_stale", status)

    def test_a_refusal_of_one_candidates_tree_cannot_hold_the_others(self) -> None:
        """A refusal the candidate's own tree causes (its lock leaves a sibling
        out, say) is first a queue error; the batch lands one at a time, and
        when the same candidate is refused again after another landed, it is
        bounced."""

        (self.control / "refuse-own").write_text(OWN_REFUSAL)
        (self.control / "refuse-own-if").write_text("bad.lock")
        bad = self.push(self.session("bad"), ("bad.lock", "x\n"))
        good = self.push(self.session("good"), ("good.rs", "x\n"))
        q = self.make_queue()
        q.state["seen"] = {"bad": {"sha": bad, "first_seen": 1}, "good": {"sha": good, "first_seen": 2}}
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [good], "the other candidate is not held")
        self.assertIsNone(self.bounce("bad", bad), "a first refusal bounces no one")
        q.suspect_until = 0.0
        q.step()
        self.assertEqual(self.bounce("bad", bad)["reason"], lq.RED)
        self.assertIn("committed_lock_sibling_pin_stale", self.bounce("bad", bad)["detail"])
        self.assertEveryTipGated()

    def test_an_alert_that_was_not_delivered_is_sent_again(self) -> None:
        (self.control / "refuse-own").write_text(OWN_REFUSAL)
        (self.control / "refuse").write_text("ops-host:ops@mgr")
        (self.control / "fleet-down").write_text("")
        self.push(self.session("one"), ("one.rs", "x\n"))
        q = self.make_queue(alert="ops-host:ops@mgr")
        q.step()
        self.assertFalse(q.state["queue_error"]["alerted"], "neither the hub nor fleet-campaign delivered it")
        (self.control / "refuse").unlink()
        q.suspect_until = 0.0
        q.step()
        self.assertTrue(q.state["queue_error"]["alerted"])
        q.suspect_until = 0.0
        q.step()
        self.assertEqual(len(self.ah_calls("ops-host:ops@mgr")), 2, "one failed delivery, one delivered, no more")

    # -- siblings at the lock's pins (§3.3) ------------------------------------

    def sibling(self, name: str) -> tuple[Path, list[str]]:
        """A sibling repository beside the queue's checkout, with two published commits."""

        remote = self.tmp / f"{name}.git"
        self.run_git(self.tmp, "init", "-q", "--bare", "-b", "agents", str(remote))
        work = self.tmp / f"{name}-author"
        self.run_git(self.tmp, "clone", "-q", str(remote), str(work))
        self.run_git(work, "checkout", "-q", "-b", "agents")
        # ``keep`` is the same in both commits: a local edit of it survives a checkout.
        shas = [self.write_commit(work, {"v": f"{i}\n", "keep": "k\n"}, f"v{i}") for i in range(2)]
        self.run_git(work, "push", "-q", "origin", "agents")
        self.declare(name)
        return remote, shas

    def declare(self, name: str) -> None:
        """Declares ``name`` in the workspace (``repos/<name>.toml``) the queue's checkout sits in."""

        (self.tmp / "repos").mkdir(exist_ok=True)
        (self.tmp / "repos" / f"{name}.toml").write_text(f'schema = "reprobuild.workspace.repo.v2"\n\n[repo]\nname = "{name}"\npath = "{name}"\n')

    def lock_pinning(self, name: str, url: str, rev: str) -> str:
        return (
            'schema = "reprobuild.solved-graph-lock.v3"\n\n[lock]\n'
            f'deps = [{{ name = "agent-harbor", self = "true", coord_kind = "vcs", revision = "{self.base}" }}, '
            f'{{ name = "{name}", coord_kind = "vcs", url = "{url}", revision = "{rev}" }}]\n'
        )

    def test_the_gate_runs_with_siblings_at_the_revisions_the_lock_pins(self) -> None:
        remote, (old, new) = self.sibling("pkgs")
        q = self.make_queue()
        here = self.clone(remote, "pkgs")  # beside the queue's checkout, at the newer commit
        self.run_git(here, "checkout", "-q", "-b", "landing-queue-host")
        self.assertEqual(self.out(here, "rev-parse", "HEAD"), new)
        one = self.push(self.session("one"), ("repro.lock", self.lock_pinning("pkgs", str(remote), old)))
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [one])
        self.assertEqual(self.out(here, "rev-parse", "HEAD"), old, "the sibling is checked out at the lock's pin")
        self.assertEqual(self.out(here, "rev-parse", "landing-queue-host"), new, "detached: its branch is left as it was")

    def test_a_lock_moves_no_undeclared_repository(self) -> None:
        remote, (old, new) = self.sibling("pkgs")
        q = self.make_queue()
        here = self.clone(remote, "pkgs")
        (self.tmp / "repos" / "pkgs.toml").unlink()  # a checkout the workspace does not declare
        one = self.push(self.session("one"), ("repro.lock", self.lock_pinning("pkgs", str(remote), old)))
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [one])
        self.assertEqual(self.out(here, "rev-parse", "HEAD"), new, "an undeclared name moves nothing")

    def test_a_lock_never_moves_the_queues_own_checkout(self) -> None:
        q = self.make_queue()
        self.declare("q-checkout")  # even when the workspace declares it
        lock = (
            'schema = "reprobuild.solved-graph-lock.v3"\n\n[lock]\n'
            f'deps = [{{ name = "q-checkout", coord_kind = "vcs", url = "x", revision = "{self.base}" }}]\n'
        )
        one = self.push(self.session("one"), ("repro.lock", lock))
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [one])
        self.assertEqual(self.agents(), self.out(q.c.checkout, "rev-parse", "HEAD"), "the gated checkout is the landed tip, not the lock's pin")

    def test_a_pin_on_no_branch_of_the_siblings_origin_is_a_queue_error(self) -> None:
        remote, _ = self.sibling("pkgs")
        q = self.make_queue()
        here = self.clone(remote, "pkgs")
        local = self.write_commit(here, {"local": "x\n"}, "never pushed")
        self.run_git(here, "checkout", "-q", "HEAD~1")
        one = self.push(self.session("one"), ("repro.lock", self.lock_pinning("pkgs", str(remote), local)))
        q.step()
        self.assertIsNone(self.bounce("one", one))
        self.assertEqual(q.state["queue_error"]["codes"], ["sibling_not_pinned"])
        self.assertIn("on no branch of its origin", q.state["queue_error"]["detail"])

    def test_a_pin_the_sibling_lacks_is_fetched(self) -> None:
        remote, (old, _) = self.sibling("pkgs")
        q = self.make_queue()
        self.run_git(self.tmp, "init", "-q", "-b", "main", str(self.tmp / "pkgs"))
        here = self.tmp / "pkgs"
        self.run_git(here, "remote", "add", "origin", str(remote))
        self.write_commit(here, {"other": "x\n"}, "unrelated")
        self.push(self.session("one"), ("repro.lock", self.lock_pinning("pkgs", str(remote), old)))
        q.step()
        self.assertEqual(self.out(here, "rev-parse", "HEAD"), old)

    def test_a_sibling_that_cannot_be_pinned_is_a_queue_error_not_a_red(self) -> None:
        remote, (old, _) = self.sibling("pkgs")
        q = self.make_queue(alert="ops-host:ops@mgr", remote_notify=None)
        here = self.clone(remote, "pkgs")
        # A file both pins share: git would carry the edit across a checkout,
        # so only the queue's own refusal keeps the sibling untouched.
        (here / "keep").write_text("local edit\n")
        one = self.push(self.session("one"), ("repro.lock", self.lock_pinning("pkgs", str(remote), old)))
        gates = len(self.gate_log())
        q.step()
        self.assertEqual(len(self.gate_log()), gates, "no gate runs on a workspace the lock does not describe")
        self.assertIsNone(self.bounce("one", one))
        self.assertEqual((here / "keep").read_text(), "local edit\n")
        self.assertEqual(self.out(here, "rev-parse", "HEAD"), self.out(remote, "rev-parse", "agents"), "the sibling did not move")
        self.assertIn("pkgs", q.state["queue_error"]["detail"])
        self.assertEqual(len(self.sent("ops-host:ops@mgr")), 1)

    def test_a_gate_that_times_out_twice_bounces(self) -> None:
        (self.control / "sleep").write_text("5")
        sha = self.push(self.session("slow"), ("slow.rs", "x\n"))
        q = self.make_queue(gate_timeout=1)
        q.step()
        self.assertIsNone(self.bounce("slow", sha), "a first timeout is retried")
        q.step()
        self.assertEqual(self.bounce("slow", sha)["reason"], lq.GATE_TIMEOUT)
        self.assertEqual(self.agents(), self.base)

    def _stop_mid_gate(self, q: lq.Queue) -> threading.Thread:
        """Stops ``q`` the way systemd stops its unit, once a gate is running.

        KillMode=control-group sends SIGTERM to every process of the unit at
        once: the gate's hooks and the queue alike. The gate's group gets it
        here first and the queue a moment later, the order that bounced
        hub-perf-fanout-h@98f2ff5b2790 as red after an out-of-memory kill
        stopped the unit (2026-12-06 22:40).
        """

        def stop() -> None:
            deadline = time.monotonic() + 60
            while q.gate_process is None and time.monotonic() < deadline:
                time.sleep(0.05)
            time.sleep(0.5)
            os.killpg(q.gate_process.pid, signal.SIGTERM)
            time.sleep(0.2)
            q.request_stop()

        thread = threading.Thread(target=stop, daemon=True)
        thread.start()
        return thread

    @staticmethod
    def restarted(q: lq.Queue) -> lq.Queue:
        """The queue systemd starts again: same configuration, state read from disk."""

        fresh = lq.Queue(q.c)
        fresh.log = q.log
        return fresh

    def test_a_gate_ended_by_the_queue_s_own_stop_is_not_red(self) -> None:
        (self.control / "sleep").write_text("5")
        sha = self.push(self.session("cut"), ("cut.rs", "x\n"))
        q = self.make_queue()
        self._stop_mid_gate(q)  # it runs beside the step
        q.step()
        self.assertIsNone(self.bounce("cut", sha), "a stop is not the candidate's verdict")
        self.assertEqual(q.state["timeouts"].get(sha), 1, "it counts as a gate that did not finish")
        self.assertEqual(self.agents(), self.base)
        # Vacuity guard: the same gate, not stopped, lands (the sleep alone is no failure).
        (self.control / "sleep").unlink()
        again = self.restarted(q)
        again.step()
        self.assertIsNone(self.bounce("cut", sha))
        self.assertNotEqual(self.agents(), self.base, "the restarted queue gated the snapshot again and landed it")

    def test_a_snapshot_whose_gate_two_stops_end_bounces_as_not_finishing(self) -> None:
        # A gate that fills the unit's memory is killed with the unit on every
        # restart; Restart=always must not re-gate it forever.
        (self.control / "sleep").write_text("5")
        sha = self.push(self.session("cut"), ("cut.rs", "x\n"))
        q = self.make_queue()
        for _ in range(2):
            self._stop_mid_gate(q)
            q.step()
            q = self.restarted(q)
        self.assertEqual(self.bounce("cut", sha)["reason"], lq.GATE_TIMEOUT)
        self.assertEqual(self.agents(), self.base)

    # -- never stuck (§4) -----------------------------------------------------

    def test_a_restart_records_a_batch_that_landed_and_abandons_one_that_did_not(self) -> None:
        sha = self.push(self.session("feat"), ("f.rs", "x\n"))
        q = self.make_queue(remote_notify=None)
        q.step()
        landed = self.agents()
        # Pretend the queue died after its push, before recording.
        fresh = lq.Queue(lq.Config(**{**q.c.__dict__, "instance": "q-restarted"}))
        fresh.log = lambda m: None
        reg_store = fresh.store
        def forget() -> list[Path]:
            reg = reg_store.registration("feat")
            reg.last_landed_snapshot = reg.last_landed_merge = reg.last_landed_at = None
            path = reg_store.root / "branches" / "feat.toml"
            path.write_text(reg.to_toml())
            return [path]
        reg_store.write(forget, "test: forget the landing")
        fresh.state["in_flight"] = {"base": self.base, "tip": landed, "merged": [{"branch": "feat", "sha": sha, "session": "host-feat:feat@mgr", "merge": landed}]}
        fresh.recover()
        notices = self.sent("host-feat:feat@mgr")
        self.assertEqual(len(notices), 2, "the first run's notice, then the recovered one")
        self.assertIn("Gate: not measured (the landing was recorded after a restart).", notices[-1])
        calls = self.ah_calls("host-feat:feat@mgr")
        self.assertEqual([c["operation_id"] for c in calls], [lq.notice_operation_id("landed", sha, c["message"]) for c in calls])
        self.assertNotEqual(calls[0]["operation_id"], calls[1]["operation_id"], "another text, another id: never a 409 at the hub")
        self.manager_store.refresh()
        self.assertEqual(self.manager_store.registration("feat").last_landed_merge, landed)
        # A batch whose tip never reached agents is abandoned, never pushed.
        fresh.state["in_flight"] = {"base": landed, "tip": "f" * 40, "merged": []}
        fresh.recover()
        self.assertIsNone(fresh.state["in_flight"])
        self.assertEqual(self.agents(), landed)

    # -- session side (§1) --------------------------------------------------

    def test_pre_push_check_refuses_agents_from_a_registered_branch_only_in_queue_mode(self) -> None:
        s = self.session("feat")
        sha = self.write_commit(s, {"f.rs": "x\n"}, "work")
        records = s.parent / "ws" / ".repro" / "records"
        records.parent.mkdir(parents=True)
        shutil.move(str(s), str(s.parent / "ws" / "agent-harbor"))
        repo = s.parent / "ws" / "agent-harbor"
        self.run_git(self.tmp, "clone", "-q", "-b", "latest", str(self.records), str(records))
        env = {"PRE_COMMIT_REMOTE_BRANCH": "refs/heads/agents", "PRE_COMMIT_TO_REF": sha, "PRE_COMMIT_FROM_REF": self.base}
        self.assertIsNone(lq.pre_push_check(env, repo), "direct mode: pushing agents is today's flow")
        store = lq.Store(records)

        def queue_mode() -> list[Path]:
            path = store.root / "config.toml"
            path.write_text('mode = "queue"\n')
            return [path]

        store.write(queue_mode, "test: queue mode")
        self.assertIn("landing queue", lq.pre_push_check(env, repo))
        # The registered branch itself may be pushed (fast-forward).
        own = {**env, "PRE_COMMIT_REMOTE_BRANCH": "refs/heads/feat"}
        self.assertIsNone(lq.pre_push_check(own, repo))
        # ...but not rewritten (R1).
        self.run_git(repo, "reset", "-q", "--hard", self.base)
        rewritten = self.write_commit(repo, {"g.rs": "y\n"}, "rewritten")
        self.assertIn("R1", lq.pre_push_check({**own, "PRE_COMMIT_TO_REF": rewritten, "PRE_COMMIT_FROM_REF": sha}, repo))

    def test_pre_push_check_fails_open_without_a_record_store(self) -> None:
        s = self.session("feat")
        sha = self.write_commit(s, {"f.rs": "x\n"}, "work")
        env = {"PRE_COMMIT_REMOTE_BRANCH": "refs/heads/agents", "PRE_COMMIT_TO_REF": sha, "PRE_COMMIT_FROM_REF": self.base}
        self.assertIsNone(lq.pre_push_check(env, s))

    def test_registration_survives_concurrent_writers(self) -> None:
        # Each writer has its own clone, as each manager and the queue do.
        names = [f"r{i}" for i in range(6)]
        stores = [lq.Store(self.clone(self.records, f"writer-{name}", "latest")) for name in names]
        threads = [
            threading.Thread(target=lq.register, args=(store, name, f"h:{name}", "t"), kwargs={"allow_unbound": True})
            for name, store in zip(names, stores)
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.manager_store.refresh()
        self.assertEqual(sorted(r.branch for r in self.manager_store.registrations()), names)


    def test_writers_sharing_one_store_checkout_do_not_break_each_others_refresh(self) -> None:
        """voice-mgr's BPP drivers, 2026-11-25: processes refreshing one shared
        .repro/records at once failed with "Cannot rebase onto multiple
        branches" (overlapping ``git pull`` runs, two FETCH_HEAD entries)."""

        shared = self.clone(self.records, "shared-store", "latest")
        mover = lq.Store(self.clone(self.records, "mover-store", "latest"))
        script = (
            "import sys; from pathlib import Path\n"
            f"sys.path.insert(0, {str(Path(lq.__file__).parent)!r})\n"
            "import land_queue as lq\n"
            "store = lq.Store(Path(sys.argv[1]))\n"
            "for round in range(4):\n"
            "    store.refresh()\n"
            "    lq.register(store, f'{sys.argv[2]}-{round}', f'h:{sys.argv[2]}', 't', allow_unbound=True)\n"
        )
        # Git's repository pointers would aim the writers at another repository
        # (scripts/hook_test_env.py); the harness's identity and config stay.
        pointers = ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY")
        env = {k: v for k, v in os.environ.items() if k not in pointers and k != "AH_LANDING_STORE"}
        writers = [
            subprocess.Popen([sys.executable, "-c", script, str(shared), f"w{i}"], env=env,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            for i in range(6)
        ]
        for round in range(4):  # the remote moves under them, from another clone
            lq.register(mover, f"mover-{round}", "h:mover", "t", allow_unbound=True)
        outputs = [w.communicate(timeout=300)[0] for w in writers]
        for writer, output in zip(writers, outputs):
            self.assertEqual(writer.returncode, 0, output)
        self.manager_store.refresh()
        expected = sorted([f"w{i}-{r}" for i in range(6) for r in range(4)] + [f"mover-{r}" for r in range(4)])
        self.assertEqual(sorted(r.branch for r in self.manager_store.registrations()), expected)

    def _a_draft_then_its_published_record(self, draft: str, published: str) -> tuple[Path, str]:
        """ra-cli-start, 2026-11-26: a commit made on -003 and pushed from a
        sibling workspace on -002 left -003's post-commit draft untracked in
        its store; once -002 published the record, every refresh on -003 failed
        with "untracked working tree files would be overwritten"."""

        name = "locks/agent-harbor/agent-harbor/" + "ab" * 20 + ".toml"
        here = self.manager_store.path
        (here / name).parent.mkdir(parents=True, exist_ok=True)
        (here / name).write_text(draft, encoding="utf-8")
        elsewhere = self.clone(self.records, "other-host-store", "latest")
        self.write_commit(elsewhere, {name: published}, "lock: publish")
        self.run_git(elsewhere, "push", "-q", "origin", "HEAD:latest")
        return here, name

    def test_a_refresh_takes_a_published_record_its_identical_draft_was_in_the_way_of(self) -> None:
        here, name = self._a_draft_then_its_published_record("sha = 1\n", "sha = 1\n")
        self.manager_store.refresh()
        self.assertEqual((here / name).read_text(encoding="utf-8"), "sha = 1\n")
        self.assertEqual(self.run_git(here, "status", "--porcelain").stdout, "")

    def test_a_draft_that_differs_from_the_published_record_is_moved_aside_not_lost(self) -> None:
        here, name = self._a_draft_then_its_published_record("sha = 1\nhost = 'here'\n", "sha = 1\n")
        with contextlib.redirect_stderr(io.StringIO()) as err:
            self.manager_store.refresh()
        self.assertEqual((here / name).read_text(encoding="utf-8"), "sha = 1\n")
        aside = Path(self.run_git(here, "rev-parse", "--path-format=absolute", "--git-path",
                                  lq.Store.DISPLACED_DRAFTS).stdout.strip()) / name
        self.assertEqual(aside.read_text(encoding="utf-8"), "sha = 1\nhost = 'here'\n")
        self.assertIn(str(aside), err.getvalue())

    def test_other_untracked_files_are_left_alone(self) -> None:
        here, name = self._a_draft_then_its_published_record("sha = 1\n", "sha = 1\n")
        unrelated = here / "locks" / "agent-harbor" / "agent-harbor" / ("cd" * 20 + ".toml")
        unrelated.write_text("draft\n", encoding="utf-8")
        self.manager_store.refresh()
        self.assertEqual(unrelated.read_text(encoding="utf-8"), "draft\n")


def _runquota_tools() -> tuple[str, str] | None:
    """The ``runquota`` client and ``runquotad`` daemon on PATH, if both are there."""

    client, daemon = shutil.which("runquota"), shutil.which("runquotad")
    return (client, daemon) if client and daemon else None


@unittest.skipUnless(_runquota_tools(), "needs runquota and runquotad on PATH (the gate's lease is tested against the real ones)")
class GateLeaseTests(Harness, unittest.TestCase):
    """The gate's push under a RunQuota lease (§3.3, "The gate's lease").

    Real ``runquota`` and ``runquotad``: a private daemon with a 4 GiB memory
    budget stands in for the gate host's. It is private (its own socket,
    ``RUNQUOTA_ENDPOINT_SCOPE=private``) so the test never touches the host's
    daemon or its budget. The gate itself is QueueTests' recording stand-in,
    for the reason the module docstring gives; it also records whether it ran
    inside the bridge's jobserver.
    """

    setUp = QueueTests.setUp
    gated_checkout = QueueTests.gated_checkout
    make_queue = QueueTests.make_queue
    gate_log = QueueTests.gate_log

    def start_daemon(self, memory_gib: int = 4) -> dict[str, str]:
        """A private runquotad; the environment that points the queue's push at it."""

        client, daemon = _runquota_tools()
        # A Unix socket path has a 108-byte limit, so not under self.tmp.
        rundir = Path(tempfile.mkdtemp(prefix="rqlq-", dir="/tmp"))
        rundir.chmod(0o700)
        self.addCleanup(shutil.rmtree, rundir, ignore_errors=True)
        env = {**os.environ, "RUNQUOTA_SOCKET": str(rundir / "rq.sock"), "RUNQUOTA_ENDPOINT_SCOPE": "private"}
        proc = subprocess.Popen(
            [daemon, "--socket", env["RUNQUOTA_SOCKET"], "--cpu-milli", "8000",
             "--memory-bytes", str(memory_gib * 1024**3), "--estimate-db", str(rundir / "est.db"),
             "--observation-db", str(rundir / "obs.db"), "--no-write-stats", "--log-file", str(rundir / "d.log")],
            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        self.addCleanup(lambda: (proc.terminate(), proc.wait(timeout=30)))
        deadline = time.monotonic() + 30
        while subprocess.run([client, "status"], env=env, capture_output=True).returncode != 0:
            self.assertIsNone(proc.poll(), f"runquotad exited: {(rundir / 'd.log').read_text() if (rundir / 'd.log').exists() else ''}")
            self.assertLess(time.monotonic(), deadline, "runquotad did not answer within 30 s")
            time.sleep(0.2)
        return env

    def hold_memory(self, env: dict[str, str], gib: int, seconds: float) -> float:
        """Holds ``gib`` of the budget for ``seconds`` from now; returns when it ends (wall clock)."""

        client, _ = _runquota_tools()
        started = self.tmp / "holder-started"
        holder = subprocess.Popen(
            [client, "acquire", "--cpu", "1000", "--mem", f"{gib}GiB", "--",
             "sh", "-c", f'touch "$0"; sleep {seconds}', str(started)],
            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        self.addCleanup(lambda: holder.poll() is None and (holder.kill(), holder.wait()))
        deadline = time.monotonic() + 30
        while not started.exists():
            self.assertIsNone(holder.poll(), "the holder's lease was not granted")
            self.assertLess(time.monotonic(), deadline, "the holder's lease was not granted within 30 s")
            time.sleep(0.05)
        return time.time() + seconds

    def lease(self, memory: str = "2GiB") -> list[str]:
        client, _ = _runquota_tools()
        prefix = lq.gate_lease_prefix(client, memory=memory, width="1:2")
        self.assertIsNotNone(prefix, "the runquota on PATH has no jobserver verb")
        return prefix

    def jobserver_log(self) -> list[tuple[float, str]]:
        path = self.control / "jobserver.log"
        return [(float(t), s) for t, s in (line.split() for line in path.read_text().splitlines())] if path.exists() else []

    def test_a_gate_waits_for_room_and_its_timeout_starts_at_the_grant(self) -> None:
        env = self.start_daemon(memory_gib=4)
        sha = self.push(self.session("feat"), ("f.rs", "x\n"))
        # 3 of the 4 GiB are taken for 6 s, so a gate asking for 2 GiB must
        # wait. Its timeout (3 s) is shorter than the wait: counted from the
        # launch, the gate would time out before it started.
        freed = self.hold_memory(env, 3, 6)
        (self.control / "sleep").write_text("1")
        q = self.make_queue(gate_lease=self.lease("2GiB"), env=env, gate_timeout=3)
        held_at: list[float] = []
        take_hold = q.take_hold
        q.take_hold = lambda base: (held_at.append(time.time()), take_hold(base))[1]  # a spy: the real hold is taken
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha], "the batch landed after its gate waited")
        [(gate_started, inside)] = self.jobserver_log()
        self.assertEqual(inside, "fifo", "the gate ran inside the bridge's jobserver")
        self.assertGreaterEqual(gate_started, freed - 0.5, "the gate started only once the memory was free")
        self.assertGreaterEqual(q.metrics["landing_gate_lease_wait_seconds"], 3)
        self.assertEqual(q.metrics["landing_gate_unleased_total"], 0)
        holds = (self.control / "holds.log").read_text().splitlines()
        self.assertTrue(holds[0].split()[3:], "the hold was in place when the gate ran")
        self.assertEqual(len(held_at), 1)
        self.assertGreaterEqual(held_at[0], freed - 0.5, "no hold while the gate waited for its lease")
        self.assertLessEqual(held_at[0], gate_started, "the hold came before the gate's hooks")

    def test_a_gate_whose_bridge_dies_leaves_nothing_running(self) -> None:
        # The bridge gives the push a process group of its own and ends it
        # when it exits normally. A bridge killed outright cannot: its push
        # would go on unleased and unheld, and could land the batch behind
        # the queue's back. The queue ends that group itself.
        env = self.start_daemon(memory_gib=4)
        sha = self.push(self.session("feat"), ("f.rs", "x\n"))
        (self.control / "sleep").write_text("120")
        (self.control / "ignore-term").write_text("")
        pid_file = self.control / "gate.pid"

        def kill_the_bridge() -> None:
            deadline = time.monotonic() + 60
            while not pid_file.exists() and time.monotonic() < deadline:
                time.sleep(0.1)
            pid = int(pid_file.read_text())
            while pid > 1:  # up from the hook: git, then the bridge
                pid = int(re.search(r"^PPid:\s+(\d+)", Path(f"/proc/{pid}/status").read_text(), re.M).group(1))
                if b"jobserver" in Path(f"/proc/{pid}/cmdline").read_bytes():
                    os.kill(pid, signal.SIGKILL)
                    return

        killer = threading.Thread(target=kill_the_bridge)
        killer.start()
        q = self.make_queue(gate_lease=self.lease("2GiB"), env=env)
        q.step()
        killer.join()
        gate = Path(f"/proc/{int(pid_file.read_text())}/status")
        self.assertFalse(gate.exists() and "zombie" not in gate.read_text(), "the push's hook survived its bridge")
        self.assertNotEqual(self.landed_snapshots(self.base), [sha], "nothing landed behind the queue's back")

    def test_a_bridge_failure_of_its_own_is_the_queue_s_error_not_a_red(self) -> None:
        # The lease is granted, but the bridge cannot make its jobserver's
        # directory (TMPDIR names none), so it exits 1 without starting the
        # push, and without the daemon's "no lease" answer.
        env = {**self.start_daemon(memory_gib=4), "TMPDIR": str(self.tmp / "no-such-dir")}
        sha = self.push(self.session("feat"), ("f.rs", "x\n"))
        q = self.make_queue(gate_lease=self.lease(), env=env)
        q.step()
        self.assertEqual(self.agents(), self.base, "nothing lands")
        self.assertIsNone(self.bounce("feat", sha), "the batch is not blamed")
        self.assertEqual(self.jobserver_log(), [], "the push never ran, not even unleased")
        self.assertEqual(q.metrics["landing_gate_unleased_total"], 0)
        self.assertIn("RunQuota bridge failed", q.state["queue_error"]["detail"])

    def test_flags_the_bridge_rejects_fail_at_startup(self) -> None:
        client, _ = _runquota_tools()
        with self.assertRaises(lq.LandQueueError):
            lq.gate_lease_prefix(client, memory="14GB")
        with self.assertRaises(lq.LandQueueError):
            lq.gate_lease_prefix(client, width="8:1")

    def test_a_request_the_host_cannot_grant_is_gated_without_a_lease(self) -> None:
        env = self.start_daemon(memory_gib=4)
        sha = self.push(self.session("feat"), ("f.rs", "x\n"))
        q = self.make_queue(gate_lease=self.lease("6GiB"), env=env)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha], "a refused lease does not bounce the batch")
        self.assertIsNone(self.bounce("feat", sha))
        self.assertEqual(self.jobserver_log()[0][1], "-", "the second run is the push alone")
        self.assertEqual(q.metrics["landing_gate_lease_refused_total"], 1)
        self.assertEqual(q.metrics["landing_gate_unleased_total"], 1)

    def step_ended_after_the_wait(self, q: lq.Queue, during_the_wait: Callable[[], None]) -> None:
        """A round that ends at the read after the wait for the lease; ``during_the_wait`` runs once, after the read before it."""

        run_gate = q._run_gate

        def spy(*args, **kwargs):
            q._run_gate = run_gate
            during_the_wait()
            return run_gate(*args, **kwargs)

        q._run_gate = spy
        started = time.monotonic()
        with self.assertRaisesRegex(lq.LandQueueError, "is not started after the wait for its lease"):
            q.step()
        self.assertLess(time.monotonic() - started, 60, "the waiting push is ended, not left to its own deadline")
        self.assertEqual(self.jobserver_log(), [], "the push never started")
        self.assertEqual(self.agents(), self.base, "nothing lands")

    def test_a_registration_closed_during_the_wait_for_the_lease_is_not_pushed(self) -> None:
        # Mutation: the read at the grant removed from ``_run_gate``.
        env = self.start_daemon(memory_gib=4)
        gone = self.push(self.session("gone"), ("gone.rs", "x\n"))
        keep = self.push(self.session("keep"), ("keep.rs", "x\n"))
        # More than half of the budget: the next round's gate gets its lease
        # only if this one gave its own back.
        q = self.make_queue(gate_lease=self.lease("3GiB"), env=env)
        self.step_ended_after_the_wait(q, lambda: lq.close(self.manager_store, "gone"))
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [keep], "the next round lands the other")
        self.assertEqual([inside for _, inside in self.jobserver_log()], ["fifo"])
        self.assertIsNone(self.bounce("gone", gone))
        self.assertNotIn("queue_error", q.state)

    def test_a_registration_closed_before_a_refused_lease_is_not_pushed(self) -> None:
        # Mutation: the read before the run without a lease removed from ``_run_gate``.
        env = self.start_daemon(memory_gib=4)
        gone = self.push(self.session("gone"), ("gone.rs", "x\n"))
        q = self.make_queue(gate_lease=self.lease("6GiB"), env=env)
        self.step_ended_after_the_wait(q, lambda: lq.close(self.manager_store, "gone"))
        self.assertIsNone(self.bounce("gone", gone))

    def test_a_store_that_cannot_be_read_at_the_grant_ends_the_round_without_a_verdict(self) -> None:
        # Mutation: the read's error not caught at the grant, or the push made anyway.
        env = self.start_daemon(memory_gib=4)
        sha = self.push(self.session("feat"), ("f.rs", "x\n"))
        q = self.make_queue(gate_lease=self.lease("3GiB"), env=env)
        refresh = q.store.refresh
        unreadable = mock.Mock(side_effect=lq.LandQueueError("the store does not answer"))
        self.step_ended_after_the_wait(q, lambda: setattr(q.store, "refresh", unreadable))
        self.assertIsNone(self.bounce("feat", sha))
        q.store.refresh = refresh
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha], "the next round lands it")

    def test_with_no_daemon_the_gate_runs_and_is_counted_unleased(self) -> None:
        rundir = Path(tempfile.mkdtemp(prefix="rqlq-", dir="/tmp"))
        self.addCleanup(shutil.rmtree, rundir, ignore_errors=True)
        env = {**os.environ, "RUNQUOTA_SOCKET": str(rundir / "absent.sock"), "RUNQUOTA_ENDPOINT_SCOPE": "private"}
        sha = self.push(self.session("feat"), ("f.rs", "x\n"))
        q = self.make_queue(gate_lease=self.lease(), env=env)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        self.assertEqual(self.jobserver_log()[0][1], "-")
        self.assertEqual(q.metrics["landing_gate_unleased_total"], 1)
        self.assertEqual(q.metrics["landing_gate_lease_refused_total"], 0)

    def test_the_probe_refuses_a_runquota_without_the_verb(self) -> None:
        old = self.tmp / "runquota-old"
        old.write_text("#!/bin/sh\necho 'usage: runquota COMMAND'\nexit 0\n")
        old.chmod(0o755)
        self.assertIsNone(lq.gate_lease_prefix(str(old)))
        self.assertIsNone(lq.gate_lease_prefix(str(self.tmp / "missing")))


class DiagnosticsTests(unittest.TestCase):
    """What a bounce names from a gate log (§3.5), in prek's indented output."""

    LOG = (
        "clippy (whole workspace).......Failed\n"
        "  error[E0425]: cannot find function `extra` in crate `alpha`\n"
        "   --> crates/gamma/src/lib.rs:2:12\n"
        "    |\n"
        "  scripts/tool.py:7: refused\n"
        "  error: could not compile `gamma` (lib) due to 1 previous error\n"
        "   --> /nix/store/abc-dep/src/lib.rs:1:1\n"
    )

    def test_a_reproducibility_refusal_after_passing_hooks_is_the_queues_own(self) -> None:
        log = "clippy (whole workspace)......Passed\n" + OWN_REFUSAL
        self.assertEqual(lq.own_refusal(log)[0], ["committed_lock_sibling_pin_stale"])
        self.assertIn("repro lock refresh", lq.own_refusal(log)[1])

    def test_a_failed_hook_makes_any_refusal_a_red(self) -> None:
        self.assertIsNone(lq.own_refusal(self.LOG + OWN_REFUSAL))

    def test_any_property_the_check_fails_is_named(self) -> None:
        log = (
            "repro check: mode=pre-push project=agent-harbor branch=b\n"
            "repro check: reprobuild-packages: dirty [2 files]\n"
            "repro check: platform: lock-backend-unreachable \u2014 retry\n"
            "repro check: lock coherence: 1 needing attention, 0 informational\n"
        )
        self.assertEqual(lq.own_refusal(log)[0], ["dirty", "lock-backend-unreachable"])

    def test_a_check_that_refused_without_a_named_property_is_still_the_queues(self) -> None:
        log = "repro check: mode=pre-push project=agent-harbor branch=b\nrepro check: error: cannot read the lock\n"
        self.assertEqual(lq.own_refusal(log)[0], ["repro_check_refused"])

    def test_a_hook_dispatcher_refusal_after_passing_hooks_is_the_queues_own(self) -> None:
        log = "clippy (whole workspace)......Passed\n" + HOOK_CONTRACT_REFUSAL
        codes, detail = lq.own_refusal(log)
        self.assertEqual(codes, ["hook_contract_mismatch"])
        self.assertIn("hooks ensure --vcs", detail)
        self.assertNotIn("clippy-push-gate", detail, "only the dispatcher's lines")

    def test_any_other_hook_dispatcher_refusal_is_the_queues_own(self) -> None:
        log = "repro hooks: pre-push: the chained hook .git/hooks/pre-push.local cannot start\nerror: failed to push\n"
        self.assertEqual(lq.own_refusal(log)[0], ["repro_hooks_refused"])

    def test_the_dispatchers_provenance_note_after_a_passing_check_is_no_refusal(self) -> None:
        log = (
            "repro check: mode=pre-push project=agent-harbor branch=b\nrepro check: OK\n"
            "repro hooks: pre-push above was produced by /nix/store/x-reprobuild-0.2.24/bin/repro (resolved from PATH).\n"
            "error: failed to push some refs\n"
        )
        self.assertIsNone(lq.own_refusal(log))

    def test_the_provenance_note_beside_a_check_refusal_names_the_checks_property(self) -> None:
        log = OWN_REFUSAL + "repro hooks: pre-push above was produced by /nix/store/x/bin/repro (resolved from PATH).\n"
        self.assertEqual(lq.own_refusal(log)[0], ["committed_lock_sibling_pin_stale"])

    def test_a_dispatcher_warning_after_a_passing_check_is_no_refusal(self) -> None:
        log = (
            "repro check: mode=pre-push project=agent-harbor branch=b\nrepro check: OK\n"
            "repro hooks: pre-push is running as pre-push.legacy\nerror: failed to push some refs\n"
        )
        self.assertIsNone(lq.own_refusal(log), "the check passed: the remote refused, as before")

    def test_a_failed_hook_beside_a_dispatcher_refusal_is_a_red(self) -> None:
        self.assertIsNone(lq.own_refusal(self.LOG + HOOK_CONTRACT_REFUSAL))

    def test_a_remote_rejection_after_a_passing_check_is_the_queues_own(self) -> None:
        codes, detail = lq.own_refusal(REMOTE_REJECTION)
        self.assertEqual(codes, ["remote_rejected"])
        self.assertIn("[remote rejected] (failed)", detail)
        self.assertNotIn("vulnerabilities", detail, "the remote's banner is no reason")

    def test_a_rejection_in_gits_human_format_is_recognised(self) -> None:
        log = " ! [remote rejected]   a88b843be192 -> agents (pre-receive hook declined)\nerror: failed to push some refs\n"
        self.assertEqual(lq.own_refusal(log)[0], ["remote_rejected"])

    def test_a_failed_hook_beside_a_remote_rejection_is_a_red(self) -> None:
        self.assertIsNone(lq.own_refusal(self.LOG + REMOTE_REJECTION))

    def test_a_passing_check_is_no_refusal(self) -> None:
        log = "repro check: mode=pre-push project=agent-harbor branch=b\nrepro check: OK\nerror: failed to push some refs\n"
        self.assertIsNone(lq.own_refusal(log))

    def test_advisory_and_informational_check_lines_are_no_refusal(self) -> None:
        advisory = "".join(line + "\n" for line in OWN_REFUSAL.splitlines() if "committed_lock_sibling_pin_stale" not in line)
        self.assertEqual(lq.own_refusal(advisory)[0], ["repro_check_refused"], "notices are never named as a property")
        self.assertIsNone(lq.own_refusal(advisory + "repro check: OK\n"))
        self.assertIsNone(lq.own_refusal(""), "no check ran")

    def test_locations_are_read_from_rustc_arrows_and_leading_paths_but_not_absolute_ones(self) -> None:
        self.assertEqual(lq.diagnostic_paths(self.LOG), {"crates/gamma/src/lib.rs", "scripts/tool.py"})

    def test_the_extract_keeps_each_error_block(self) -> None:
        extract = lq.extract_diagnostics(self.LOG)
        self.assertIn("error[E0425]", extract)
        self.assertIn("--> crates/gamma/src/lib.rs:2:12", extract)

    def test_a_location_inside_a_submodule_belongs_to_whoever_moved_its_pin(self) -> None:
        self.assertTrue(lq._owned("platform/crates/x/src/lib.rs", {"platform"}))
        self.assertFalse(lq._owned("platformx/lib.rs", {"platform"}))


def _have(tool: str) -> bool:
    return shutil.which(tool) is not None


@unittest.skipUnless(_have("openssl"), "needs openssl (the dev shell)")
class GitHubAppTests(unittest.TestCase):
    """The queue's App identity (§6), against a local token endpoint (module docstring)."""

    def setUp(self) -> None:
        import http.server
        import threading

        self.tmp = Path(tempfile.mkdtemp(prefix="land-queue-app-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.key = self.tmp / "app.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", str(self.key)], check=True, capture_output=True)
        self.public = self.tmp / "app.pub"
        subprocess.run(["openssl", "pkey", "-in", str(self.key), "-pubout", "-out", str(self.public)], check=True, capture_output=True)
        self.clock = [1_800_000_000.0]
        self.requests: list[dict] = []
        self.status = 201
        test = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self) -> None:  # noqa: N802 - the http.server API
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                test.requests.append({"path": self.path, "auth": self.headers["Authorization"], "body": body})
                reply = json.dumps({"token": f"ghs_{len(test.requests)}", "expires_at": lq._iso(test.clock[0] + 3600)}).encode()
                self.send_response(test.status)
                self.send_header("Content-Length", str(len(reply)))
                self.end_headers()
                self.wfile.write(reply)

            def log_message(self, *args: object) -> None:
                pass

        self.server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.app = lq.GitHubApp("4242", "77", self.key, ["agent-harbor"], f"http://127.0.0.1:{self.server.server_port}", lambda: self.clock[0])

    def test_the_jwt_is_signed_by_the_app_key_and_names_the_app(self) -> None:
        header, payload, signature = self.app.jwt().split(".")
        pad = lambda part: base64.urlsafe_b64decode(part + "=" * (-len(part) % 4))  # noqa: E731
        claims = json.loads(pad(payload))
        self.assertEqual(json.loads(pad(header)), {"alg": "RS256", "typ": "JWT"})
        self.assertEqual(claims, {"iss": "4242", "iat": 1_800_000_000 - 60, "exp": 1_800_000_000 + 540})
        sig = self.tmp / "sig"
        sig.write_bytes(pad(signature))
        verified = subprocess.run(
            ["openssl", "dgst", "-sha256", "-verify", str(self.public), "-signature", str(sig)],
            input=f"{header}.{payload}".encode(), capture_output=True,
        )
        self.assertEqual(verified.returncode, 0, verified.stderr)

    def test_a_token_is_minted_per_installation_cached_and_renewed_before_it_expires(self) -> None:
        self.assertEqual(self.app.token(), "ghs_1")
        request = self.requests[0]
        self.assertEqual(request["path"], "/app/installations/77/access_tokens")
        self.assertTrue(request["auth"].startswith("Bearer "), request)
        self.assertEqual(request["body"], {"permissions": {"contents": "write"}, "repositories": ["agent-harbor"]})
        self.clock[0] += 49 * 60
        self.assertEqual(self.app.token(), "ghs_1", "cached until ten minutes before expiry")
        self.clock[0] += 2 * 60
        self.assertEqual(self.app.token(), "ghs_2")

    def test_a_refused_token_is_an_error_not_a_push_without_one(self) -> None:
        self.status = 401
        with self.assertRaisesRegex(lq.LandQueueError, "HTTP 401"):
            self.app.token()

    def test_the_token_reaches_the_queue_s_repository_only(self) -> None:
        url = "https://github.com/agent-harbor/agent-harbor.git"
        env = self.app.git_env({**os.environ, "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "core.askPass", "GIT_CONFIG_VALUE_0": ""}, url)
        self.assertEqual(env["GIT_CONFIG_COUNT"], "2", "appended to configuration already in the environment")
        expected = "Authorization: Basic " + base64.b64encode(b"x-access-token:ghs_1").decode()

        def header_for(target: str) -> str:
            return subprocess.run(["git", "config", "--get-urlmatch", "http.extraHeader", target], env=env, capture_output=True, text=True).stdout.strip()

        self.assertEqual(header_for(url), expected)
        self.assertEqual(header_for("https://github.com/agent-harbor/agent-harbor-manifests.git"), "", "the record store keeps the host's credentials")
        self.assertNotIn("ghs_1", " ".join(env.get(k, "") for k in env if not k.startswith("GIT_CONFIG_VALUE")))
        with self.assertRaisesRegex(lq.LandQueueError, "HTTPS"):
            self.app.git_env({}, "git@github.com:agent-harbor/agent-harbor.git")

    def test_the_store_names_the_installation_per_repository(self) -> None:
        store = self.tmp / "store"
        (store / "landing" / "agent-harbor").mkdir(parents=True)
        self.assertIsNone(lq.Store(store, "agent-harbor").github_app())
        (store / "landing" / "agent-harbor" / "config.toml").write_text('mode = "direct"\n[github_app]\napp_id = 4242\ninstallation_id = 77\n')
        self.assertEqual(lq.Store(store, "agent-harbor").github_app(), {"app_id": "4242", "installation_id": "77"})
        self.assertIsNone(lq.Store(store, "other-repo").github_app())


#: The specifiers the unit files use (systemd.unit(5), "Specifiers"), as a user manager fills them.
SPECIFIERS = {"%h": "/home/user", "%t": "/run/user/1000"}


def read_unit(path: Path) -> dict[str, list[tuple[str, str]]]:
    """A unit file's ``Key=value`` settings by section, in order (a key may repeat, as Environment= does)."""

    sections: dict[str, list[tuple[str, str]]] = {}
    current: list[tuple[str, str]] = []
    for line in path.read_text().splitlines():
        line = line.strip()
        if not line or line.startswith(("#", ";")):
            continue
        if line.startswith("[") and line.endswith("]"):
            current = sections.setdefault(line[1:-1], [])
            continue
        key, _, value = line.partition("=")
        current.append((key, value))
    return sections


def unit_setting(unit: dict[str, list[tuple[str, str]]], section: str, key: str) -> list[str]:
    return [value for k, value in unit.get(section, []) if k == key]


def systemd_argv(command: str, env: dict[str, str], specifiers: dict[str, str]) -> list[str]:
    """``command`` as systemd turns it into argv (systemd.service(5), "Command lines").

    Specifiers first, then quoting; a word that is only ``$VAR`` becomes the
    variable's value split at whitespace (no word when it is empty or unset),
    ``${VAR}`` inside a word is replaced in place, and ``$$`` is a literal ``$``.
    https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Command%20lines
    """

    for specifier, value in specifiers.items():
        command = command.replace(specifier, value)
    argv: list[str] = []
    for word in shlex.split(command):
        alone = re.fullmatch(r"\$([A-Za-z_][A-Za-z0-9_]*)", word)
        if alone:
            argv.extend(env.get(alone.group(1), "").split())
            continue
        argv.append(re.sub(r"\$\$|\$\{([A-Za-z_][A-Za-z0-9_]*)\}", lambda m: env.get(m.group(1), "") if m.group(1) else "$", word))
    return argv


class UnitFileTests(unittest.TestCase):
    """The unit files start the queue they mean to (see the module docstring)."""

    SERVICE = ROOT / "scripts" / "land-queue.service"
    TEMPLATE = ROOT / "scripts" / "land-queue@.service"
    REQUIRED = ("LAND_QUEUE_CHECKOUT", "LAND_QUEUE_STORE", "LAND_QUEUE_REPO", "LAND_QUEUE_STATE_DIR", "LAND_QUEUE_METRICS")

    def example_instance(self) -> dict[str, str]:
        """The example instance file in the template's header comment."""

        found = dict(re.findall(r"^#   ([A-Z][A-Z0-9_]*)=(.*)$", self.TEMPLATE.read_text(), re.M))
        self.assertTrue(set(self.REQUIRED) <= set(found), found)
        return found

    def template_argv(self, env: dict[str, str], key: str = "ExecStart") -> list[str]:
        unit = read_unit(self.TEMPLATE)
        self.assertEqual(unit_setting(unit, "Service", "EnvironmentFile"), ["%h/.config/land-queue/%i.env"])
        [command] = unit_setting(unit, "Service", key)
        return systemd_argv(command, env, {**SPECIFIERS, "%i": "codetracer"})

    def parse_queue_argv(self, argv: list[str], checkout: str, script: str, env: dict[str, str]):
        """Checks the launcher in front of the queue's arguments, then parses them with the queue's parser."""

        self.assertEqual(argv[:6], ["/usr/bin/env", "direnv", "exec", checkout, "python3", script], argv)
        # The parser's defaults read the service's environment ($AH_LANDING_HUB, ...).
        with mock.patch.dict(os.environ, env, clear=True):
            return lq.build_parser().parse_args(argv[6:])

    def test_the_template_s_example_instance_parses_as_a_run_of_the_queue(self) -> None:
        env = self.example_instance()
        checkout = env["LAND_QUEUE_CHECKOUT"]
        args = self.parse_queue_argv(self.template_argv(env), checkout, f"{checkout}/scripts/land_queue.py", env)
        self.assertEqual(args.command, "run")
        self.assertEqual(args.checkout, Path(checkout))
        self.assertEqual(args.store, Path(env["LAND_QUEUE_STORE"]))
        self.assertEqual(args.repo, "codetracer")
        self.assertEqual(args.state_dir, Path(env["LAND_QUEUE_STATE_DIR"]))
        self.assertEqual(args.metrics, Path(env["LAND_QUEUE_METRICS"]))
        self.assertEqual((args.no_lock_records, args.batch_max), (True, 2), "LAND_QUEUE_FLAGS, split into options")
        self.assertEqual(args.hub, env["AH_LANDING_HUB"], "the instance file is the queue's environment")

    def test_the_template_without_extra_flags_passes_none(self) -> None:
        env = {k: v for k, v in self.example_instance().items() if k != "LAND_QUEUE_FLAGS"}
        checkout = env["LAND_QUEUE_CHECKOUT"]
        argv = self.template_argv(env)
        self.assertNotIn("", argv, "an unset $LAND_QUEUE_FLAGS is no argument, not an empty one")
        args = self.parse_queue_argv(argv, checkout, f"{checkout}/scripts/land_queue.py", env)
        self.assertEqual((args.no_lock_records, args.batch_max), (False, 4))

    def test_the_template_refuses_to_start_without_each_required_variable(self) -> None:
        full = self.example_instance()
        for missing in (None, *self.REQUIRED):
            env = {k: v for k, v in full.items() if k != missing}
            argv = self.template_argv(env, "ExecStartPre")
            ran = subprocess.run(argv, env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), **env},
                                 capture_output=True, text=True, timeout=30, check=False)
            if missing is None:
                self.assertEqual(ran.returncode, 0, ran.stderr)
            else:
                self.assertNotEqual(ran.returncode, 0, missing)
                self.assertIn(f"{missing} is not set in /home/user/.config/land-queue/codetracer.env", ran.stderr)

    def test_land_queue_service_still_starts_today_s_queue(self) -> None:
        """agent-harbor's own unit is the one the gate host runs: its ExecStart parses to these arguments."""

        unit = read_unit(self.SERVICE)
        env = dict(value.partition("=")[::2] for value in unit_setting(unit, "Service", "Environment"))
        env = {k: v.replace("%t", SPECIFIERS["%t"]) for k, v in env.items()}
        [command] = unit_setting(unit, "Service", "ExecStart")
        args = self.parse_queue_argv(systemd_argv(command, env, SPECIFIERS), ".", "scripts/land_queue.py", env)
        self.assertEqual(vars(args), {
            "command": "run",
            "checkout": Path("."),
            "store": Path("../.repro/records"),
            "repo": "agent-harbor",
            "once": False,
            "batch_max": 4,
            "max_staleness_hours": 24,
            "min_interval_minutes": 0,
            "interval_max_hours": 4,
            "gate_timeout_minutes": 45,
            "poll_seconds": 30,
            "state_dir": Path("/home/user/.local/state/agent-harbor-land-queue"),
            "metrics": Path("/home/user/.local/state/node-exporter-textfile/agent_harbor_landing_queue.prom"),
            "ah": "ah",
            "hub": "macbook-2012",
            "host": socket.gethostname(),
            "notify": "fleet-campaign send {host} {window} {message}",
            "remote_notify": "/home/user/.local/bin/fleet-campaign send {host} {window} {message}",
            "notify_check": "fleet-campaign status {host} {window}",
            "notify_check_delay": 10.0,
            "notify_submit": "fleet-campaign send {host} {window} --keys --force Enter",
            "notify_submit_tries": 3,
            "notify_submit_wait": 5.0,
            "migration_dir": None,
            "alert_session": None,
            "no_lock_records": False,
            "no_lease": False,
            "no_hold": False,
            "no_gate_lease": False,
            "gate_lease_memory": "22GiB",
            "gate_lease_width": "4:4",
            "app_key": None,
            "no_require_review": True,
            "enforce_unbound_since": "2026-12-15T05:00:00Z",  # the grandfather cutoff (at or before the deploy)
            "managed_hook_sha256": None,
            "submodule_url": [],
        })

    def test_land_queue_service_caps_the_gate_s_memory(self) -> None:
        """nixos-ci-bare-004 (31 GB) ran out of memory on 2026-11-27 at 11:44 with
        the service at 11.7 GB: no limit, CARGO_BUILD_JOBS=32. A gate at eight
        jobs then peaked at 12-14 GB, and MemoryHigh=10G throttled it until its
        git calls timed out (memory.pressure full ~88%, 2026-11-27 to -29), so
        the service has a hard limit only. At eight jobs the gate's compiles
        still starved the host (2026-12-04), and its clippy peaked at 17.7 GB,
        so a 14 GB limit killed it even at four jobs. A cold whole-workspace
        gate at four jobs then peaked at 19.2 GiB and was OOM-killed at 20 GB
        nine times (2026-12-01 to -06): four jobs, 26 GB, a 22 GiB lease."""

        unit = read_unit(self.SERVICE)
        self.assertEqual(unit_setting(unit, "Service", "MemoryHigh"), [])
        self.assertEqual(unit_setting(unit, "Service", "MemoryMax"), ["26G"])
        self.assertEqual(unit_setting(unit, "Service", "MemorySwapMax"), ["0"])
        self.assertIn("CARGO_BUILD_JOBS=4", unit_setting(unit, "Service", "Environment"))
        self.assertNotIn("CARGO_BUILD_JOBS=8", unit_setting(unit, "Service", "Environment"))

    def test_the_template_keeps_land_queue_service_s_service_semantics(self) -> None:
        service, template = read_unit(self.SERVICE), read_unit(self.TEMPLATE)
        for section, key in (
            ("Unit", "After"),
            ("Service", "Type"),
            ("Service", "NotifyAccess"),
            ("Service", "Restart"),
            ("Service", "RestartSec"),
            ("Service", "WatchdogSec"),
            ("Service", "TimeoutStartSec"),
            ("Service", "TimeoutStopSec"),
            ("Service", "KillMode"),
            ("Install", "WantedBy"),
        ):
            self.assertEqual(unit_setting(template, section, key), unit_setting(service, section, key), key)
            self.assertTrue(unit_setting(service, section, key), key)
        self.assertIn("TMUX_TMPDIR=%t", unit_setting(template, "Service", "Environment"))


@unittest.skipUnless(_have("prek") and _have("cargo-clippy"), "needs prek and cargo clippy (the dev shell)")
class RealGateTests(Harness, unittest.TestCase):
    """The queue with the repository's real clippy gate (module docstring)."""

    def setUp(self) -> None:
        from scripts import test_clippy_push_gate as gate_tests

        # Build the seven-crate fixture with the gate tests' own setup, then
        # take its seeded remote as our origin.
        fixture = type("F", (gate_tests.PushGateFixture, unittest.TestCase), {"runTest": lambda self: None})()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        self.gate = gate_tests
        self.fixture = fixture
        self.tmp = fixture.tmp
        seed = self.tmp / "seed"
        self.init_harness({}, seed_dir=seed)
        self.base = self.agents()
        self.target = self.tmp / "queue-target"

    def make_queue(self) -> lq.Queue:
        checkout = self.clone(self.origin, "queue-checkout")
        self.fixture.sh(checkout, self.fixture.prek, "install", "--hook-type", "pre-push")
        # The queue pushes only through reprobuild's managed dispatcher (#493);
        # here a stand-in with its marker chains to prek's hook, as the
        # dispatcher chains to pre-push.repro-local.
        hooks = checkout / ".git" / "hooks"
        (hooks / "pre-push").rename(hooks / "pre-push.repro-local")
        (hooks / "pre-push").write_text('#!/bin/sh\n# reprobuild hook dispatcher (test stand-in)\n'
                                        'exec "$(dirname "$0")/pre-push.repro-local" "$@"\n')
        (hooks / "pre-push").chmod(0o755)
        store = self.clone(self.records, "queue-store", "latest")
        env = {**self.fixture.env, "CARGO_TARGET_DIR": str(self.target)}
        config = lq.Config(
            checkout=checkout, store=store, use_lease=False, lock_command=None, notify=None,
            poll_seconds=0, git_timeout=120, gate_timeout=900, env=env,
        )
        queue = lq.Queue(config)
        queue.log = lambda m: None
        return queue

    def last_log(self, q: lq.Queue) -> str:
        logs = sorted(q.c.log_dir.glob("*.log"), key=lambda p: p.stat().st_mtime)
        return logs[-1].read_text()

    def test_docs_only_is_not_linted_and_a_crate_change_is(self) -> None:
        q = self.make_queue()
        docs = self.push(self.session("docs"), ("README.md", "docs only\n"))
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [docs])
        output = self.last_log(q)
        self.assertIn("changes no file a workspace member compiles -> nothing to lint", output)
        self.assertEqual(set(self.gate.CHECKING.findall(output)), set())
        crate = self.push(self.session("crate"), ("crates/alpha/src/lib.rs", "pub fn value() -> i32 {\n    3\n}\n"))
        q.step()
        self.assertIn(crate, self.landed_snapshots(self.base))
        self.assertIn("alpha", self.gate.CHECKING.findall(self.last_log(q)))

    def test_a_change_that_breaks_a_crate_it_never_touched_is_caught(self) -> None:
        """The X/Y case of §3.3: disjoint files and crates, broken through a dependency."""

        q = self.make_queue()
        # Y: gamma starts calling alpha::extra (gamma's files only).
        uses = self.push(self.session("uses"), ("crates/alpha/src/lib.rs", "pub fn value() -> i32 {\n    1\n}\npub fn extra() -> i32 {\n    1\n}\n"))
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [uses])
        caller = self.session("caller")
        self.push(caller, ("crates/gamma/src/lib.rs", "pub fn twice() -> i32 {\n    alpha::extra() * 2\n}\n"))
        # X: another branch, cut before `caller`, removes alpha::extra (alpha's files only).
        remover = self.session("remover")
        rsha = self.push(remover, ("crates/alpha/src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n"))
        csha = self.out(caller, "rev-parse", "HEAD")
        q.state["seen"] = {"caller": {"sha": csha, "first_seen": 1}, "remover": {"sha": rsha, "first_seen": 2}}
        q.step()
        landed = self.landed_snapshots(self.base)
        bounced = [n for n, s in (("caller", csha), ("remover", rsha)) if self.bounce(n, s)]
        self.assertEqual(len(bounced), 1, f"exactly one of the two is bounced (landed {landed})")
        self.assertEqual(len(landed), 2, "the other lands")
        record = self.bounce(bounced[0], csha if bounced[0] == "caller" else rsha)
        self.assertEqual(record["reason"], lq.RED)
        self.assertIn("crates/gamma/src/lib.rs", record["detail"], Path(record["log"]).read_text())

    def test_a_tip_pushed_under_rule_0_is_never_the_passed_side_of_a_merge(self) -> None:
        """§3.3 rule 2 with rule 0: the passed side of the queue's merge is only ``A``.

        The session pushes its registered branch through the real pre-push
        hook, from a worktree of the queue's own checkout, so the two share
        the gate's pass cache: anything rule 0 recorded there would be found
        by the queue's gate. Rule 0 records nothing, and the queue's gate
        lints the candidate's change against the landed tip ``A``.
        """

        q = self.make_queue()
        first = self.push(self.session("first"), ("crates/alpha/src/lib.rs", "pub fn value() -> i32 {\n    4\n}\n"))
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [first])
        landed = self.agents()

        lq.register(self.manager_store, "driver", "host-driver:driver@mgr", "test", allow_unbound=True)
        workspace = self.tmp / "driver-workspace"
        workspace.mkdir()
        self.run_git(self.tmp, "clone", "-q", "-b", "latest", str(self.records), str(workspace / ".repro" / "records"))
        driver = workspace / "agent-harbor"
        self.run_git(q.c.checkout, "worktree", "add", "-q", "-b", "driver", str(driver), landed)
        cache = Path(self.out(q.c.checkout, "rev-parse", "--path-format=absolute", "--git-common-dir")) / "ah-clippy-push-gate"  # the gate's CACHE_DIR_NAME
        passes = lambda: sorted(p.name for p in cache.glob("*") if not p.name.startswith("report-"))  # noqa: E731
        before = passes()
        self.assertTrue(before, "the first landing recorded its pass")

        tip = self.write_commit(driver, {"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    5\n}\n"}, "driver work")
        pushed = self.fixture.sh(driver, "git", "push", "origin", "HEAD:refs/heads/driver", check=False,
                                 env={**self.fixture.env, "CARGO_TARGET_DIR": str(self.tmp / "driver-target")})
        output = pushed.stdout + pushed.stderr
        self.assertEqual(pushed.returncode, 0, output)
        self.assertIn("registered with the landing queue", output)
        self.assertEqual(set(self.gate.CHECKING.findall(output)), set(), output)
        self.assertEqual(passes(), before, "rule 0 recorded no pass")

        self.review("driver", tip)
        q.step()
        self.assertEqual(self.landed_snapshots(landed), [tip])
        gated = self.last_log(q)
        self.assertIn(f"is the clean merge of {landed[:12]}, which passed", gated)
        self.assertNotIn(f"clean merge of {tip[:12]}", gated)
        self.assertIn("beta", self.gate.CHECKING.findall(gated), gated)

    def test_a_lost_race_onto_a_docs_only_interloper_reuses_the_passed_tree(self) -> None:
        q = self.make_queue()
        sha = self.push(self.session("feat"), ("crates/alpha/src/lib.rs", "pub fn value() -> i32 {\n    4\n}\n"))
        other = self.clone(self.origin, "interloper")
        interloper = self.write_commit(other, {"NOTES.md": "direct\n"}, "direct")
        self.run_git(other, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/interloper")
        (self.origin / "move-to").write_text(interloper)
        q.step()
        self.assertEqual(self.landed_snapshots(self.base), [sha])
        self.assertEqual(q.metrics["landing_lost_races_total"], 1)
        output = self.last_log(q)
        self.assertIn("which passed, with", output)
        self.assertIn("the incoming change touches no lint input -> nothing to lint", output)


class CertainlyUndeliveredTest(unittest.TestCase):
    def test_an_origin_busy_refusal_certainly_delivered_nothing(self) -> None:
        """G1 f4: the session's machine refused the prompt as busy, so the notice is unreachable, not failed."""

        said = ("Error: the prompt was not sent to session s1: origin busy (the machine running it is "
                "delivering as many relayed prompts as it takes); retry in 5 s")
        self.assertTrue(lq._certainly_undelivered(said))
        self.assertTrue(lq._certainly_undelivered('Error: Too Many Requests: {"code":"origin_busy"} (HTTP 429)'))
        self.assertFalse(lq._certainly_undelivered(
            "Error: the prompt was not delivered to session s1: delivery_uncertain; delivery state pending"))

if __name__ == "__main__":
    unittest.main()
