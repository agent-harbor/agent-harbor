# Size limits for the session files Agent Harbor reads

When Agent Harbor records a session (`ah task`, `ah claude`, `ah codex` and the
other agent launchers) or reads one with `ah session-file`, it reads the
coding agent's own session files: its transcripts and their metadata. The
agent writes those files, so Agent Harbor reads them in bounded pieces and
never holds more than a fixed amount of one in memory. A damaged file, or an
agent that writes something enormous, cannot exhaust the memory of the process
that records the session.

The limits are far above what agents write in ordinary use. This page lists
them and what happens to a session that goes past one. Each of the outcomes
below is intended. None of them is a bug.

## The limits

- **Per line: 32 MiB.** The longest transcript line (one record) Agent
  Harbor keeps. A session document that is read whole, as one record, is
  bounded by this too.
- **Per read: 1 MiB.** The most Agent Harbor takes from a session file at
  once.
- **Per session, history: 256 MiB.** The most Agent Harbor reads of a file
  besides following its new lines: the existing part of a file that a watch
  starts at the end of, or a file that it checks whole.

The live tail has no total. While an agent runs, Agent Harbor follows its
session file for as long as the agent writes it. The memory that takes depends
on the longest line, not on the size of the file.

## What happens past a limit

- **A line longer than 32 MiB is skipped.** Agent Harbor logs a warning and
  goes on with the next line. The records around the skipped line convert as
  they would without it. The line is counted as an entry that failed to
  parse, at its byte offset, so `ah session-file` reports it together with the
  lines that are not valid JSON. The loss is never silent.
- **A watch that starts at the end of a file reads at most the last 256 MiB of
  its history.** The Gemini CLI and GitHub Copilot CLI watchers read the
  existing part of a session file to recognise what comes after it. In a
  longer file, a later record that refers back to something before those
  256 MiB, such as an update to an earlier Gemini message or a repeat of a
  Copilot event, can be reported as new.
- **A legacy Gemini CLI session document (`session-*.json`) larger than
  32 MiB is not read.** Such a document is one record. A one-shot read
  (`ah session-file`) ends without its events and counts it as one entry that
  failed to parse. A live watch waits until the document is replaced by one
  within the limit.
- **A Goose JSONL session file larger than 256 MiB is not checked against
  Goose's database.** Agent Harbor normally skips a legacy JSONL file whose
  session Goose has already moved into its SQLite database. A file over the
  limit is read as a session of its own, even when the database also holds it.
- **A MiniMax Code `manifest.json` larger than 32 MiB is not read.** The
  session id then comes from the session directory's name.

## Changing the limits

The limits are fixed in the code (`JsonlFramingLimits::SESSION_WATCHERS` in
`crates/ah-agents/src/session_watchers/jsonl_framing.rs`), and no setting
changes them. If real sessions of yours come near them, file an issue with the
agent, the size of the file and of its longest line.
