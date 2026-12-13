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
  bounded by this too. The GitHub Copilot CLI watcher is stricter: it keeps
  at most 16 MiB of one `events.jsonl` record, where a tool's whole output
  lands.
- **Per read: 1 MiB.** The most Agent Harbor takes from a session file at
  once. The GitHub Copilot CLI watcher takes 64 KiB at a time.
- **Per session, history: 256 MiB.** The most Agent Harbor reads of a file
  besides following its new lines: the existing part of a file that a watch
  starts at the end of, or a file that it checks whole.
- **Per record, parsing: 256 MiB.** A rough upper estimate of the memory that
  parsing one record as JSON would take. It counts each value, object and
  string the text holds, so a short line of many tiny values (`[0,0,0,…]`)
  can be costlier than a long line of text. A JSON document written inside a
  string of a record (tool arguments, a tool's input or result) is checked
  against it too before it is parsed, as is a document read whole: a Cursor
  message blob or bubble, a legacy Gemini CLI session document or a MiniMax
  Code manifest. A VS Code Copilot Chat session log's replay may hold at
  most this much in all, counting the array elements an assignment past an
  array's end adds.
- **Per database value: 32 MiB.** The longest value Agent Harbor reads from
  an agent's SQLite store (Cursor, Goose, OpenCode, ZCode, Zed and
  AntiGravity): a message, a part, a step, a thread or a blob. Agent Harbor
  learns a value's length before it reads any of it, and the connections
  its session watchers and its session discovery open to such a store
  refuse to load a longer value (those of a session import do not yet). A
  compressed Zed thread may decompress to at most this length.
- **Per session file read whole: 32 MiB.** The longest file that Agent
  Harbor reads in one piece: an OpenCode 1.1.x message or part file, a VS Code
  Copilot Chat session document (`.json`), a Zed text thread, or an
  AntiGravity IDE trajectory (`.pb`). A Copilot Chat session log (`.jsonl`) is
  read as a session's history, up to 256 MiB.
- **Special files.** Agent Harbor opens a session file only when it is one
  regular file. It does not follow a symlink at the file itself, and it does
  not open a FIFO, a device or a directory.

The live tail has no total. While an agent runs, Agent Harbor follows its
session file for as long as the agent writes it. The memory that takes depends
on the longest line, not on the size of the file.

## What happens past a limit

- **A line longer than 32 MiB is skipped** (a GitHub Copilot CLI record
  longer than 16 MiB). Agent Harbor logs a warning and goes on with the next
  line. The records around the skipped line convert as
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
- **A Cursor `workspace.json` larger than 64 KiB is not read.** The
  composer's working directory is then unknown.
- **A Cursor protobuf message of more than about 2 million fields is not
  decoded.** It reads as a message that does not decode. This bounds the
  field list only: the whole decode, a sub-agent's nested state included, is
  not yet bounded.
- **A JSON document inside a string that would cost more than 256 MiB to
  parse is kept as text.** The tool call shows its arguments as the string
  they were written as, unparsed, as it shows arguments that are not JSON.
- **A record that would cost more than 256 MiB to parse is skipped
  unparsed.** It is handled like a line longer than 32 MiB: it is counted as
  an entry that failed to parse, at its offset.
- **A database value longer than 32 MiB is not read.** An OpenCode, ZCode or
  Goose message or part of that size is skipped. It is counted once as an
  entry that failed to parse. An AntiGravity step whose payload is that large
  is rendered from the step's plain columns, as a payload that does not
  decode is. A Cursor blob of that size reads as missing, and the
  conversation's renderer reports the gap. A Zed thread of that size cannot
  be read: Agent Harbor reports it as too large, and the store's other
  threads still read.
- **A session file read whole that is larger than its limit is not read.**
  The reader reports it as too large. An OpenCode 1.1.x message or part file
  of that size, or one that would cost more than 256 MiB to parse, is
  skipped instead: it is counted once as an entry that failed to parse, and
  the session's other files still convert. An AntiGravity watch re-reads a
  `.pb` only when its length, modification time or inode changes.
- **A symlink, FIFO or device as the session file is not opened.** A live
  watch keeps waiting for a regular file at that path. A FIFO cannot stall it,
  because the open does not block.

## Changing the limits

The limits are fixed in the code, and no setting changes them:
`JsonlFramingLimits::SESSION_WATCHERS` in
`crates/ah-agents/src/session_watchers/jsonl_framing.rs` for the line, read,
history and parse limits, and `MAX_RECORD_VALUE_BYTES` in
`crates/ah-agents/src/session_watchers/store_value_bounds.rs` for database
values and whole files. If real sessions of yours come near them, file an issue with the
agent, the size of the file and of its longest line.
