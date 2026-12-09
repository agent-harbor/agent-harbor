# Claude Code: the Enter after a paste right after `--resume` is ignored

<!-- cspell:ignore unrun -->

Status: **not ready to file.** The minimal reproduction here does not
reproduce the defect, on the version it was first reproduced on or on the
latest release, so there is no `ISSUE.md`.

## What was observed

Recorded in
`issues/2026-11-06-after-a-resume-claude-code-leaves-a-dequeued-background-task-notice-unrun-and-a-pasted-note-waits-in-the-composer.org`:
in the fleet, and in a reproduction on Claude Code 2.1.312 (2026-11-06), a
note pasted into a session right after `claude --resume` stayed in the
composer, and the Enter pressed after it was ignored; a later Enter
submitted it. It happened when the paste reached Claude Code before it had
processed its startup notice ("background shell command(s) didn't finish
before the previous session ended"), and not always even then. That
reproduction used Agent Harbor's LLM API Proxy test server as the model
backend.

## The minimal reproduction

`reproduce.sh` needs only Claude Code, tmux and python3. `mock_api.py` stands
in for the Messages API (no account, no real model requests), and Claude Code
runs with its own temporary configuration. Each run starts a session whose
turn starts `sleep 900` in the background, kills Claude Code while it runs,
resumes the session, pastes a three-line note (bracketed paste)
`PASTE_DELAY` seconds after launch, presses Enter 1 s later and again 10 s
after that, and reads the transcript for when the note was recorded
(`classify.py`).

## Result (2026-12-09, Linux; `observed-output.txt`)

| Claude Code      | API delay | paste at      | runs | first Enter submitted the note |
| ---------------- | --------- | ------------- | ---- | ------------------------------ |
| 2.1.312          | 2 s       | 0.2 s, 1 s    | 6    | 6                              |
| 2.1.322          | 0         | 0, 0.2, 0.5 s | 12   | 12                             |
| 2.1.322          | 4 s       | 0.2 s, 1 s    | 6    | 6                              |
| 2.1.337 (latest) | 2 s       | 0.2 s, 1 s    | 6    | 6                              |

In 17 of the 30 runs the paste reached Claude Code before its startup notice
was recorded, the ordering that held the note on 2026-11-06, and the first
Enter still submitted it. So this setup lacks whatever made the difference
then. Differences from the original that remain: a session with a long
history (the fleet case took about 30 s to draw), the model backend, and
several unfinished background commands rather than one.

One unrelated observation, not pursued: with an expired login, one run on
2.1.322 ignored the first Enter after the paste (startup showed "Please run
/login"); the second Enter submitted the note.

## Next

Either find the missing condition (rerun the 2026-11-06 setup with its test
server, then remove one difference at a time), or close this as not
reproducible on current versions. That choice is the operator's.
