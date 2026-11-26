# Staged agent-call demo (VUC-D1)

<!-- cspell:ignore noindex deepdml rsync -->

A call the operator answers on m1-mini. What starts the call is staged: a
button on the page, or `ring.sh` from a shell. Everything said and heard
goes through the real voice pipeline:

- the operator's microphone in the browser (getUserMedia);
- turn detection (Silero VAD and Smart Turn, the production 0.6 s veto);
- the live talker answering from the call brief, under Voice-Channel.md's
  Live Responder Prompt Contract. Either talker can be chosen per call:
  - MiniCPM-o speech-to-speech on gpu-server-002;
  - the cascade, voice-stt → Qwen on gpu-server-001 → Kokoro voice-tts;
- STT for the thinking assistant;
- the thinking assistant (Claude Code), reading the operator's workspace
  read-only;
- the reply played back.

The plan, its decisions and its verifications are VUC-D1 in
`milestones/2026-11-21-Voice-Use-Cases.milestones.org`.

## Pieces

| Piece                                                                              | Where           | Code                                                                      |
| ---------------------------------------------------------------------------------- | --------------- | ------------------------------------------------------------------------- |
| The brief: infra#2492, in the VUC-C1 template                                      | here            | `demo_brief.py`, `sources/infra-2492.json` (the PR as captured), `tests/` |
| Call mode: answer, brief item, the talker speaks first, end of call, timings       | `../conductor/` | `call_mode.py`                                                            |
| The page server: one WebSocket per page, ringing, audio both ways, the static page | `../conductor/` | `call_server.py`                                                          |
| The cascaded talker                                                                | `../conductor/` | `cascade.py`                                                              |
| The call record (0700/0600, the operator's turns as WAV)                           | `../conductor/` | `call_record.py`                                                          |
| The thinking assistant with the brief                                              | `../brain/`     | `brain.py --brief`                                                        |
| The page `/labs/call-demo`                                                         | `webui/app`     | `src/routes/labs/call-demo.tsx`, `src/components/call/`, `src/lib/voice/` |

## Tests (no microphone, no playback, no GPU server)

```sh
./run.sh pytest                                   # the brief: 13 tests
../conductor/run.sh pytest tests/test_call_mode.py tests/test_call_server.py \
  tests/test_call_brain.py tests/test_cascade.py  # call mode, server, brain, cascade
# WebUI (in the repository's dev shell, from webui/app):
yarn vitest run src/lib/voice src/components/call src/pages/call-demo
```

## Running it on m1-mini

**m1-mini builds nothing.** Every step below is announced to voice-mgr first
and runs under the load guard:

- pause while the 1-minute load is over 16;
- pause while memory pressure is critical, or warning with free memory under 20 %;
- pause while swap has grown more than 1 GB since the first check.

### 1. Build elsewhere, then copy

- **The page:** built on a build host from the landed revision with the labs
  flag, then copied:
  ```sh
  cd webui/app && VITE_AH_LABS=1 yarn build:static   # or the CSR build recipe
  rsync -a --delete <bundle>/ m1-mini:call-demo.noindex/webui-labs/
  ```
- **The sources:** only `PoC/voice-mode/`, at the landed revision:
  ```sh
  rsync -a --delete --exclude .direnv --exclude results PoC/voice-mode/ \
    m1-mini:call-demo.noindex/agent-harbor/PoC/voice-mode/
  ```
- **The brief for the thinking assistant:**
  ```sh
  ./run.sh brief urgent brief > brief-urgent.md && rsync brief-urgent.md m1-mini:call-demo.noindex/
  ```
- **The environments are VMP's,** reused as they are:
  - the venvs under `~/.cache/agent-harbor/voice-poc/` (their `uv.lock` files match);
  - the voice-mode flake, entered with `nix develop --profile`, which evaluates the same
    `flake.lock` and builds nothing.

### 2. The GPU windows

Ask voice-mgr before taking a lock. In a granted window:

- take `~/vuc-work.noindex/gpu2-lock` and `gpu1-lock` on m4 (`mkdir`, then the owner line);
- check that `GET http://gpu-server-002.home.arpa:8770/health` reports `clients: 0`;
- release both with `rmdir` at the end.

### 3. The thinking assistant: the operator starts it

The operator starts it from m1-mini's desktop tmux, so Claude Code can read
its Keychain login. It runs inside VMP's checkout's direnv shell, which
provides `claude-code-acp` and changes nothing there:

```sh
cd ~/ah/voice-mode/PoC/voice-mode && direnv exec . \
  ~/call-demo.noindex/agent-harbor/PoC/voice-mode/brain/run.sh \
  --responder none --cwd ~/m/dev --prefetch-facts \
  --brief ~/call-demo.noindex/brief-urgent.md
```

- **Read-only:** no shell and no editing tools (the brain's default). It
  never writes into `~/m/dev`.
- **The brief file:** this is the urgent variant. The call-request variant
  differs only in its Why now.

### 4. The call server

```sh
~/call-demo.noindex/agent-harbor/PoC/voice-mode/call-demo/run.sh serve
```

It listens on `127.0.0.1:8790` and keeps call records in
`~/call-demo.noindex/records/` (0700).

### 5. The call

1. Open `http://localhost:8790/labs/call-demo` on m1-mini. localhost is a
   secure context, so the microphone may be asked for.
2. Choose the kind (urgent rings), the talker and the delay, then press
   **Stage call**. Or ring it from a shell:
   `ring.sh --kind urgent --in 30 --talker cascade`.
3. Answer. The microphone opens only then. Hang up, or say "goodbye", to
   end the call.

The page shows, per turn, the time from the end of speech to the first
audible reply, and to the thinking assistant's finding. The transcript sits
beside the brief, so each answer can be checked against its facts.

The call record holds:

- `call.json`: the transcript, findings, timings and decisions;
- `turns/turn-NNN.wav`: the operator's own turns.

It is evidence for VUC-T7 and VUC-C9, is never uploaded, and the operator
may delete it.

### 6. After the session

- Stop the call server and the brain, killing only those PIDs.
- Release the locks.

### 7. A call about a real waiting session (brief_from_session.py)

The operator's request of 2026-11-26: instead of a hand-written brief, a
call about a fleet session that is waiting on his answer. The session
belongs to another manager, so voice-mgr clears it with that manager first.
Nothing is ever typed into or sent to the session.

1. **Find it:** `fleet-campaign harvest > harvest.txt` lists every session
   waiting for input, with its question (read from its transcript).
2. **Snapshot its workspace, read-only:** a `git archive` of the relevant
   repo's HEAD, streamed over ssh into a directory of your own, so nothing
   is written on the session's host (never `git worktree add`, which writes
   into its `.git`):
   ```sh
   ssh -o ControlPath=none HOST 'cd WS/agent-harbor && git rev-parse HEAD && git rev-parse --abbrev-ref HEAD && date -u +%FT%TZ' > SNAPSHOT
   ssh -o ControlPath=none HOST 'cd WS/agent-harbor && git archive --format=tar HEAD -- specs milestones issues' \
     | tar -x -C snap/agent-harbor
   ```
   If the session's question or state changes before the call, take it again.
3. **The brief:** the situation record from the report and the snapshot,
   then the writer (gpu-server-001's model: needs gpu1-lock):
   ```sh
   ./run.sh session-brief --harvest harvest.txt --session HOST:ai:N \
     --snapshot snap/agent-harbor --repo agent-harbor --revision SHA --branch BRANCH --taken-at TIME \
     --workspace WS --out brief-session/
   ```
   It writes `situation.json`, `brief.md` and `summary.txt` (0600).
4. **The thinking assistant** reads the snapshot (copied with rsync to
   `~/call-demo.noindex/`), never the live checkout: step 3's command with
   `--cwd ~/call-demo.noindex/<snapshot>` and `--brief .../brief-session/brief.md`.
5. **The call server** stages calls from that brief:
   `run.sh serve --brief-dir ~/call-demo.noindex/brief-session`.
6. **After the call:** the decision stays in the call record and in the
   thinking assistant's `verdict.md`. voice-mgr shows it to the operator;
   only if he confirms it does the session's own manager relay it.

### 8. Reading a call afterwards

```sh
~/.cache/agent-harbor/voice-poc/conductor/venv/bin/python ../conductor/call_analysis.py ~/call-demo.noindex/records/<call-id>
```

The report gives, per turn, where the time went (turn detection, the commit,
the talker's first audio, the pacing to audible), the playback's underruns
and the talker's chunk gaps, the thinking assistant's requests and
outcomes, the numbers and identifiers the agent said that neither the brief
nor a finding holds, the hosts' load during the call (sampled read-only
every 15 s), and `verdict.md` against the decisions the conductor recorded.
