# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Real fork/setsid fixture: no vendor credentials or LLM is needed.
import json
import os
import pathlib
import select
import signal
import shutil
import subprocess
import sys
import tempfile
import time

AGENT = r"""#!/usr/bin/env python3
import json, os, signal, sys, time
if '--version' in sys.argv:
    print('1.2.3 (Claude Code)')
    sys.exit(0)
def report(kind):
    with open(os.environ['TREE_PIDS'], 'a') as f:
        f.write(str(os.getpid()) + ' ' + kind + '\n')
def linger(kind):
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    report(kind)
    while True: signal.pause()
report('agent')
if os.fork() == 0:
    os.setpgid(0, 0)
    linger('new-group')
intermediate = os.fork()
if intermediate == 0:
    os.setsid()
    if os.fork() != 0: os._exit(0)
    linger('double-fork')
os.waitpid(intermediate, 0)
if 'acp' not in os.path.basename(sys.argv[0]):
    while True: signal.pause()
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request: continue
    method = request.get('method')
    if method == 'initialize':
        result = {'protocolVersion': 1, 'agentCapabilities': {}, 'authMethods': []}
    elif method == 'session/new':
        result = {'sessionId': 'test-tree-session'}
    else: result = {}
    print(json.dumps({'jsonrpc':'2.0', 'id':request['id'], 'result':result}), flush=True)
"""

# Runtime sockets need a short path; diagnostics are copied to TREE_ARTIFACTS below.
root = pathlib.Path(tempfile.mkdtemp(prefix='ah-stop-'))
artifacts = pathlib.Path(tempfile.mkdtemp(prefix='ah-stop-', dir=os.environ['TREE_ARTIFACTS']))
home = root / 'home'
home.mkdir()
bindir = root / 'bin'
bindir.mkdir()
for name in ['claude', 'claude-code-acp', 'claude-agent-acp']:
    p = bindir / name
    p.write_text(AGENT)
    p.chmod(0o755)
subprocess.run(['git', 'init', '-q', str(root)], check=True)
subprocess.run([
    'git', '-C', str(root), '-c', 'user.name=Test',
    '-c', 'user.email=test@example.invalid', 'commit', '-q',
    '--allow-empty', '-m', 'fixture',
], check=True)
env = dict(
    os.environ,
    AH_BIN=sys.argv[1],
    AH_HOME=str(home),
    AH_SOCKET_DIR=str(home / 'sockets'),
    AH_DAEMON_PID_FILE=str(home / 'server.pid'),
    AH_DAEMON_DB_PATH=str(home / 'daemon.sqlite'),
    AH_DAEMON_CONTROL_SOCK=str(home / 'daemon.sock'),
    TREE_PIDS=str(root / 'pids'),
    AH_CLAUDE_BINARY=str(bindir / 'claude'),
    PATH=str(bindir) + ':' + os.environ['PATH'],
    IN_AGENT_SHELL='test',
    # The launch below is `--non-interactive`, and Claude Code's
    # authentication preflight refuses such a launch when it can find no
    # credential at all -- not an API key, not auth in the environment, not a
    # login in the home it is about to use, not a stored setup token
    # (`ah_agents::claude`). The vendor it would start is this file's Python
    # stand-in, which never reaches Anthropic, but the preflight runs before
    # the vendor is spawned. So this fixture passed on a host carrying a
    # developer's own Claude login and, on a runner carrying none, reported
    # only "agent did not start": the refusal went to the detached run's log,
    # under CARGO_TARGET_TMPDIR, which CI does not upload.
    ANTHROPIC_API_KEY='sk-ant-not-a-real-key',
)
for key in ['AH_RECORDINGS_DIR', 'AH_RECORD_OUT_FILE', 'AH_TASK_MANAGER_SOCKET']:
    env.pop(key, None)
cmd = [sys.argv[1]]
cmd += ['session', 'new', '--agent', 'claude'] if sys.argv[2] == 'acp' else ['claude']
cmd += [
    '--json', '--detach', '--non-interactive', '--no-viewer',
    '--no-sandbox', '--working-copy', 'in-place', '--cwd', str(root),
]
if sys.argv[2] != 'acp':
    cmd += ['wait']
print('probe', root, flush=True)
pids = []
session = None

def alive(pid):
    try:
        return pathlib.Path(f'/proc/{pid}/stat').read_text().rsplit(') ', 1)[1][0] != 'Z'
    except FileNotFoundError:
        return False
try:
    result = subprocess.run(
        cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        text=True, timeout=90,
    )
    (root / 'launch.log').write_text(result.stdout)
    print('launch', result.returncode, result.stdout[-2000:], flush=True)
    assert result.returncode == 0
    session = next(
        json.loads(line)['session_id'] for line in result.stdout.splitlines()
        if line.startswith('{') and 'session_id' in line
    )
    deadline = time.monotonic() + 60
    pid_lines = []
    while time.monotonic() < deadline:
        if (root / 'pids').exists():
            pid_lines = (root / 'pids').read_text().splitlines()
            pids = [int(line.split()[0]) for line in pid_lines]
        if len(pids) == 3:
            break
        time.sleep(0.02)
    # Say which of the three is missing, not just that one is. The caller
    # cannot read this fixture's retained artifacts -- they sit under
    # CARGO_TARGET_TMPDIR on the runner, which CI does not upload -- so a bare
    # 'agent did not start' is all a CI failure ever showed. Run 41886276407
    # spent its whole 60 s here and reported exactly that.
    assert len(pids) == 3, (
        'agent did not start: after %.0fs the pids file holds %d of 3 entries %r'
        % (60.0, len(pids), pid_lines)
    )
    assert all(alive(pid) for pid in pids), 'fixture exited before stop'
    print('fixture', pids, flush=True)
    result = subprocess.run(
        [sys.argv[1], 'session', 'stop', session], env=env,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=20,
    )
    print('stop', result.returncode, result.stdout, flush=True)
    assert result.returncode == 0
    deadline = time.monotonic() + 15
    while any((alive(pid) for pid in pids)) and time.monotonic() < deadline:
        time.sleep(0.02)
    survivors = [pid for pid in pids if alive(pid)]
    assert not survivors, f'descendants survived session stop: {survivors}'
finally:
    # An assertion failure must not leave a recorder still starting its agent.
    if session is not None:
        try:
            subprocess.run(
                [sys.argv[1], 'session', 'stop', session], env=env,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10,
            )
        except subprocess.TimeoutExpired:
            pass
    if (root / 'pids').exists():
        pids = [int(line.split()[0]) for line in (root / 'pids').read_text().splitlines()]
    for pid in pids:
        if alive(pid):
            try:
                fd = os.pidfd_open(pid)
            except ProcessLookupError:
                continue
            try:
                if str(bindir).encode() in pathlib.Path(f'/proc/{pid}/cmdline').read_bytes():
                    signal.pidfd_send_signal(fd, signal.SIGKILL)
            except (FileNotFoundError, ProcessLookupError):
                pass
            finally:
                os.close(fd)
    if (home / 'server.pid').exists():
        pid = json.loads((home / 'server.pid').read_text())['pid']
        try:
            fd = os.pidfd_open(pid)
        except ProcessLookupError:
            pass
        else:
            try:
                owned_home = f'AH_HOME={home}'.encode()
                environ = pathlib.Path(f'/proc/{pid}/environ').read_bytes().split(b'\0')
                if owned_home in environ:
                    signal.pidfd_send_signal(fd, signal.SIGTERM)
                    if not select.select([fd], [], [], 5)[0]:
                        signal.pidfd_send_signal(fd, signal.SIGKILL)
                        assert select.select([fd], [], [], 5)[0], 'fixture daemon survived cleanup'
            except (FileNotFoundError, ProcessLookupError):
                pass
            finally:
                os.close(fd)

    for source in [root / 'pids', *root.rglob('*.log')]:
        if source.is_file():
            destination = artifacts / source.relative_to(root)
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, destination)
    print('retained artifacts', artifacts, flush=True)
