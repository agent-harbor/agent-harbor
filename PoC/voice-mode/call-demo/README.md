# Staged agent-call demo (VUC-D1)

<!-- cspell:ignore noindex deepdml rsync dimitar BgTTS -->

A call the operator answers on Mac mini M1. What starts the call is staged: a
button on the page, or `ring.sh` from a shell. Everything said and heard
goes through the real voice pipeline:

- the operator's microphone in the browser (getUserMedia);
- turn detection (Silero VAD and Smart Turn, the production 0.6 s veto);
- the live talker answering from the call brief, under Voice-Channel.md's
  Live Responder Prompt Contract. Either talker can be chosen per call:
  - MiniCPM-o speech-to-speech on GPU server 2;
  - the cascade, voice-stt → Qwen on GPU server 1 → Kokoro voice-tts;
  - two Bulgarian cascades, which reply in Bulgarian (§ 10 below);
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

## Running it on Mac mini M1

**Mac mini M1 builds nothing.** Every step below is announced to the voice lanes' manager first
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

- take `~/vuc-work.noindex/gpu2-lock` and `gpu1-lock` on Mac M4 (`mkdir`, then the owner line);
- check that `GET http://gpu-server-002.home.arpa:8770/health` reports `clients: 0`;
- release both with `rmdir` at the end.

### 3. The thinking assistant: the operator starts it

The operator starts it from Mac mini M1's desktop tmux, so Claude Code can read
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

1. Open `http://localhost:8790/labs/call-demo` on Mac mini M1. localhost is a
   secure context, so the microphone may be asked for.
2. Choose the kind (urgent rings), the talker and the delay, then press
   **Stage call**. Or ring it from a shell:
   `ring.sh --kind urgent --in 30 --talker cascade`.
3. Answer. The microphone opens only then. Hang up, or say "goodbye", to
   end the call.

**The cascade is the default talker,** and MiniCPM-o is labelled
experimental (the operator after window 4b, 2026-11-28).

**The prepared opening** (Voice-Channel.md, "The prepared opening",
approved 2026-11-28):

- **While the call rings,** the cascade makes the opening's words and speech
  (`CascadedTalker.prepare_response`), unheard. Answering plays them at once.
- **The opening's words join the talker's conversation,** so the user's first
  reply continues from it.
- **The page's preparing notice says the opening's state:** making, ready
  (with seconds), or "opens live" when it could not be made. MiniCPM-o
  always opens live.
- **The report marks each opening timing** "(prepared)" or "(live)".
- **Only the call's first opening is made ahead so far.** A reset-arm
  item's opening is still asked for at the switch, since its "so far"
  stitch depends on how the item before it ended.

**The call engine for the hub** (VCP-1b): `./run.sh serve --engine` also
serves `/engine/calls/{call_id}` and `/engine/talkers`, the WebSocket the
product's hub drives a call through (the frames are in
`conductor/call_server.py`'s module doc). The hub must present the bearer
token from the dev-credentials set `agent-harbor-voice`, file
`call-engine-token`; without the file the server refuses `--engine` and names
the path. The labs page is unchanged, and its endpoints answer on the loopback
only.

**The inference node's key** (IN4): once STT (8771) and TTS (8772) on
GPU server 2 move behind inference-node's node, every request to that host,
health probes included, carries `Authorization: Bearer` with the key from the
same set, file `inference-node-gpu-server-002-key`
(`conductor/node_auth.py`). No other host ever gets it. Until the file is
there no header is sent, so nothing changes before the cut-over; a node that
answers 401 is reported as a refused or missing key, naming the file.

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
   then the writer (GPU server 1's model: needs gpu1-lock):
   ```sh
   ./run.sh session-brief --harvest harvest.txt --session HOST:ai:N \
     --snapshot snap/agent-harbor --repo agent-harbor --revision SHA --branch BRANCH --taken-at TIME \
     --workspace WS --out brief-session/
   ```
   It writes `situation.json`, `brief.md`, `summary.txt` and `terms.json` (0600):
   `terms.json` lists the glossary terms the brief uses, which lead a Bulgarian
   call's STT prompt.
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

### 9. The inbox-mode experiment: one call over several items

`specs/Voice-Channel.md` § The Inbox Voice Mode (approved 2026-11-26) settles
its open question with an experiment. The same three real waiting items are
taken both ways, in random order: first on fixtures, then with the operator.
Each item is cleared with its session's manager first, as for HA-Q1. The two
arms:

- **reset** (the working design): each item gets a fresh talker and a fresh
  thinking-assistant session. A later item opens with a "so far" stitch (the
  items done, their decisions, what is open). Its assistant may read the
  earlier items' transcripts on demand, in `items-so-far.md` in the call
  record, but is not primed with them. The next item is prepared while the
  current one is discussed: its assistant session always, its talker only for
  the cascade. MiniCPM-o serves one conversation at a time, so its next talker
  is connected at the switch.
- **long**: one talker conversation and one assistant session for every item.
  Each next item enters as a new brief and a transition.

An item ends once its decision is confirmed (read back, then OK), or when the
user says "next", "skip" or "move on". The call ends after the last item.

1. **The server:** one brief directory per item (`run.sh session-brief`
   writes them):
   `run.sh serve --brief-dirs ~/call-demo.noindex/brief-1,~/call-demo.noindex/brief-2,~/call-demo.noindex/brief-3`.
   The page then offers the arm and shows "Item k of N".
2. **The thinking assistant:** README step 3's command, with `--cwd` set to a
   directory that holds the items' read-only snapshots side by side.
3. **The fixture run:** an `items/` directory with `item1/questions.txt`,
   `item2/...`. Write one question per line; the last line ends the item,
   for example "Okay, next item." Add `q1.wav` and so on, which `say` writes
   on macOS:
   `smoke.py --talker cascade --items-dir items/ --arm reset --order 2,0,1 --out report.json`.
   Without `--order`, the server picks a random order and records it.
4. **Afterwards:** `call_analysis.py` adds an **Items** section. For each item
   it gives:
   - its length;
   - its seam: the previous item's end to this item's first audible word;
   - how it ended;
   - its decisions and open questions;
   - its `verdict-<n>.md`;
   - the facts or distinctive words of another item's brief said during it:
     the cross-item leaks, a list to check by hand.

### 10. More talkers (the Bulgarian cascades)

<!-- cspell:words dimitar -->

The page offers the talkers the server is configured with, which it sends in its hello. The built-in
`minicpm` and `cascade` are always there. More come from a JSON file, `run.sh serve --talkers FILE`
(`../conductor/talker_choices.py`):

```json
[
  {
    "id": "cascade-bg-piper",
    "label": "Cascade (bg, Piper)",
    "kind": "cascade",
    "options": {
      "language": "bg",
      "tts_url": "http://<bg tts>/v1",
      "tts_model": "piper-bg",
      "tts_voice": "dimitar",
      "stt_model": "Systran/faster-whisper-large-v3"
    }
  }
]
```

A cascade entry may override `stt_url`, `stt_model`, `llm_url`, `llm_model`, `tts_url`, `tts_model`
and `tts_voice`, and set `language` (`en`, the default, or `bg`). The language pins STT to it, adds
its hint to the brief's identifier prompt, and gives the talker that language's instructions and
call items (§ 11). Any other option is refused. So is a non-English entry without its own
`tts_url`, because the server's `--tts` is the English Kokoro service.

### 11. Bulgarian cascades

<!-- cspell:disable -->

The operator asked for two Bulgarian talker choices on 2026-11-26: "Prepare both cascades and make
them easy to run." Both use voice-stt with Whisper large-v3, pinned to `language=bg`. Its prompt is
the Bulgarian test's: the brief's identifiers, then "Говорим на български, а имената от кода пишем
на латиница." The reply comes from Qwen on GPU server 1 and is spoken by the Bulgarian TTS
service (`../bg-tts/`, on GPU server 2, CPU only):

| Page choice           | `talker` id        | Voice                                                        |
| --------------------- | ------------------ | ------------------------------------------------------------ |
| "Cascade (bg, Piper)" | `cascade-bg-piper` | Piper bg_BG-dimitar (its GPL engine runs as its own process) |
| "Cascade (bg, BgTTS)" | `cascade-bg-bgtts` | BgTTS-38M-V2, with dimitar's timbre                          |

The talker speaks Bulgarian. Its instructions, opening, findings note and follow-up translate
today's (`../conductor/talker_prompts_bg.py`). The demo brief has Bulgarian plain words
(`demo_brief.PLAIN_BG`); a brief from `brief_from_session.py` stays English, and the talker answers
from it in Bulgarian. The call ends on "довиждане", "чао", "това е всичко" or "край на разговора",
as well as on the English phrases. An inbox item moves on at "следващата точка", "нататък" or
"пропусни". The thinking assistant gets the user's words through the same Bulgarian STT, with the
same prompt.

1. **Deploy the service** (the driver does this): from `../bg-tts/`, run `./deploy.sh download`
   once, then `./deploy.sh`. It is the container `voice-tts-bg` on GPU server 2 (port 8773), with no GPU
   device. `./deploy.sh status` checks it.
2. **The server offers them** from the talkers file `talkers-bg.json` (§ 10), which names the
   service at `http://gpu-server-002.home.arpa:8773/v1`. `run.sh serve` passes
   `--talkers talkers-bg.json`. Without the file, the page is not offered them, and staging one is
   refused.
3. **Pick one:** on the page, or with `ring.sh --talker cascade-bg-piper` (or `cascade-bg-bgtts`),
   which sends `{"type": "stage", ..., "talker": "cascade-bg-piper"}`. The server's `hello` lists
   the choices it offers, as `talkers: [{"id", "label"}]`.
4. **Check it without the page:** run `../bg-tts/cascade_smoke.py --tts <service>/v1 --out DIR`.
   It plays one Bulgarian question spoken by `say -v Daria` into each cascade. On 2026-11-27, with
   both models warm, the first audio came after 1.5 s for Piper and 2.5 s for BgTTS
   (`../bg-tts/results/2026-11-27-smoke.md`).

**Not ready:** identifier-heavy dictation in Bulgarian. In the Bulgarian test, identifier recall
inside Bulgarian speech is 0.39 at best, and 18-51 % of identifiers come back in Cyrillic
(`../bulgarian/results/2026-11-26-bulgarian.md`). A Cyrillic-to-Latin step before T4 is the next
thing to measure. BgTTS is fit for this internal demo, but not cleared for a product: its training
data is undocumented (`../bg-tts/README.md` § Licences and provenance). Qwen's Bulgarian has not
been measured.

<!-- cspell:enable -->
