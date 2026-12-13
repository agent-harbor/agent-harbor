# Migrating a session to another agent

`ah session migrate` moves a conversation from one coding agent to another, so
you can keep working where the first agent left off. Today it migrates
AntiGravity (`agy`) conversations into Claude Code: it converts the
conversation, installs it in Claude Code's own session store, and prints the
command that resumes it.

For the design and the traps it closes, see
[`specs/Native-Session-Migration.md`](../../specs/Native-Session-Migration.md).
For the full flag reference, see `ah session migrate --help` or the
[`ah session migrate`](../../specs/CLI/session.md#ah-session-migrate) entry
in `specs/CLI/session.md`.

## The short version

```sh
# 1. Stop the agy session you are migrating (see "The source must be stopped").
# 2. Check what would happen. Nothing is written.
ah session migrate 3fa31519-9046-4507-bdb3-244210a985dc --to claude-code --dry-run --verify
# 3. Migrate for real.
ah session migrate 3fa31519-9046-4507-bdb3-244210a985dc --to claude-code --verify
# 4. Run the resume command it printed, for example:
cd '/home/me/project' && claude --resume 3fa31519-9046-4507-bdb3-244210a985dc
```

## What you can give as the source

Each of these resolves to the same conversation:

- the bare conversation ID (a UUID), searched for under
  `~/.gemini/antigravity`, `~/.gemini/antigravity-cli`, any root given with
  `--agy-data-dir <dir>`, and the `--app_data_dir` of a running `agy`;
- `…/conversations/<id>.db`;
- `…/brain/<id>/`, as a directory or a symlink;
- `…/brain/<id>/.system_generated/logs/transcript_full.jsonl` or
  `transcript.jsonl`.

`ah` reads the most complete copy: `transcript_full.jsonl`, else the
conversation store (`conversations/<id>.db`, then `.pb`), else
`transcript.jsonl`. `transcript.jsonl` cuts long fields short, so falling back
to it prints a lossy-input warning.
Pass `--require-full` to make that fallback an error instead.

If the ID is not found, or is found in more than one data root, the error
lists the roots it searched or the matches it found.

## What `migrate` does

1. **Resolves the source** as described above. A file given as a transcript
   that is not one (another program's SQLite file, or a first line that is not
   a JSON object) is refused before it is parsed.
2. **Takes the session ID and the working directory from the source.** The
   ID is the conversation's own UUID. The working directory is the workspace
   recorded in the conversation database. `ah` never uses the directory you
   run the command from. Use `--session-id` or `--cwd` to override them. If
   the conversation recorded several workspaces, or none, the command asks
   for `--cwd`.
3. **Converts the conversation** and stamps it with the version of the
   `claude` on your `PATH` (`--target-version` overrides it).
4. **Checks whether the source is still live**, and reports the source's
   scheduled and background work (see below).
5. **With `--verify`, checks that `claude` loads the session** (see below)
   before installing anything.
6. **Installs the session** at
   `$CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl`.
   `CLAUDE_CONFIG_DIR` defaults to `~/.claude`, and `<slug>` is Claude Code's
   encoding of the working directory. An existing session with the same ID
   is never overwritten. The command fails instead and suggests
   `--session-id`.
7. **Prints** the installed path, a fidelity report, the live-state report
   and the exact resume command.

Add `--json` for the same information as one JSON object.

## What carries over

- Your messages and the agent's replies, in order.
- Every tool call with its arguments, and its result, taken from the full
  transcript. Tool calls keep their AntiGravity names, such as `view_file`
  or `run_command`. They are a record of what happened, not Claude Code
  tools, and the report says so.
- The session ID and the working directory, so `claude --resume <id>` finds
  the session and opens it in the right project.
- The model that wrote each reply, when the source records one. AntiGravity
  does not, so the replies are marked `"model": "<synthetic>"`, the value
  Claude Code itself gives replies that no model produced. Every reply
  carries a model either way: Claude Code 2.1.195 hangs when it resumes a
  session with a reply that has none.

## What is re-armed

AntiGravity can run work on a schedule. A **recurring schedule** (a
`schedule` call with a cron expression) that was still running is handed to
Claude Code to re-create: `ah` writes a re-arm prompt that asks Claude Code to
create the job again with `CronCreate`, with the same cron expression and
prompt. The prompt also notes that Claude Code's recurring jobs expire after
7 days.

The prompt is appended to the printed resume command, so it runs as your
first message in the resumed session. `ah` does not see whether the job was
created: check it in the session, and run the resume command with the prompt
only once, since each run asks for the jobs again. `--rearm-prompt-file <path>` also
writes it to a file. It is never put into the session file, and `ah` never
writes Claude Code's `scheduled_tasks.json`.

Schedules that were stopped (`manage_task kill`) or that already finished
are not live, and are left out.

## What is dropped

Some state belongs to the running `agy` process and cannot move with the
conversation:

- **One-shot waits**, such as "check the build in 10 minutes" (a `schedule`
  call with `DurationSeconds`). They wait on the source agent's own
  background tasks.
- **Background commands** that were still running. The report names each
  command. If the source is still live, the command may still be running
  under it.
- The model's private reasoning ("thinking") and AntiGravity's system
  scaffolding steps.
- Sub-agent conversations. Each one stays a separate AntiGravity
  conversation, which you can migrate on its own.

Dropped items are listed in the text and JSON output (`live_state[]` with
`disposition: dropped`) and in the re-arm prompt, so the resumed agent knows
about them too.

A transcript line longer than 32 MiB cannot carry over either. It is skipped
when the transcript is read, and counted as a line that failed to parse. See
[Size limits for the session files Agent Harbor reads](session-watcher-limits.md).

## The source must be stopped

Migrating copies the conversation. It does not move it. If `agy` is still
running the conversation, the copy is a **fork**: anything the source adds
from then on will not reach the copy, and two agents would carry on one
history without knowing about each other.

`migrate` checks for a running `agy` whose arguments name the conversation,
and for a presence lock (`<data root>/presence/<id>.lock`) that another
process holds. If it finds either, it prints a `WARNING` and reports
`live_source.live: true`. A lock file nobody holds is reported as stale and
does not count.

`ah` never stops the source for you. Stop it before you use the copy for
anything but reading: a live source still runs its recurring schedules, and
the printed resume command re-arms them in the copy too.

## Checking that the copy resumes (`--verify`)

Claude Code's session format is internal and changes between releases. With
`--verify`, `ah` asks the installed `claude` to load the session before
installing it. It runs:

```text
claude -p --resume <id> --fork-session --no-session-persistence <probe>
```

in the session's working directory, against a temporary copy of the session
store. The check passes only if `claude` exits successfully **and** the
request it builds contains both the first and the last message of the
session. It is a resume test, not a message-by-message comparison. A
session that `claude` cannot find, or whose start or end it drops, fails the
check, and so does a `claude` that has not finished after 180
seconds: it is stopped and the session is reported as not verified. A failed
check installs nothing.

`claude`'s model endpoint is pointed at a loopback endpoint inside `ah`,
which answers with a fixed reply, and any other destination is refused by a
blocking proxy inside `ah`, so the history is not sent to a model or
anywhere else. Your Claude Code settings, credentials and history are not
read or changed.

An administrator-managed Claude Code policy cannot be switched off. If the
managed settings files (or, on macOS, the managed preferences) set the model
endpoint, a provider, credentials or a proxy, or cannot be read, `--verify`
refuses to run and says which file. Only a policy `ah` cannot read, such as
a Windows registry policy that also sets its own proxy, could still route
`claude` elsewhere; then the check fails, and that request may cost model
tokens there.

`--verify` works with `--dry-run`: the planned session is checked and nothing
is installed.

## Common errors

| Message says                              | What to do                                                                            |
| ----------------------------------------- | ------------------------------------------------------------------------------------- |
| the session ID is already in the store    | Pass `--session-id <new-uuid>` to install the copy under another ID.                  |
| no working directory / several workspaces | Pass `--cwd <dir>`.                                                                   |
| the working directory does not exist      | Restore it, pass another `--cwd`, or `--allow-missing-cwd` to install anyway.         |
| cannot determine the `claude` version     | Install `claude` on `PATH`, or pass `--target-version <version>`.                     |
| lossy input / `--require-full` refuses    | `transcript_full.jsonl` is missing; the copy would have shortened tool output.        |
| `--verify failed`                         | Read the reason. Nothing was installed. Migrate without `--verify` to install anyway. |
