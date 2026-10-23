# Windsurf session format

How Windsurf, Codeium's VS Code-based IDE, stores its Cascade conversations,
and how Agent Harbor reads them (`crates/ah-agents/src/windsurf_session.rs`,
`AntiGravitySessionWatcher::for_windsurf`). This is FSA2m class M7 of
`milestones/2026-10-21-Fleet-Session-Archive.milestones.org`.

Method. The format was identified from one macOS host, using the structure of
its files only:

- file sizes and byte entropy;
- whether the file decrypts;
- protobuf field numbers, wire types and counts;
- small enum values (step types, statuses, sources).

No content was read or copied. The fixtures are synthetic
(`agy_session::trajectory::fixture`).

## Layout

`~/.codeium/<channel>/` is the language server's data directory. `<channel>` is
`windsurf`, or `windsurf-next` for the Next channel. `~/.windsurf/` holds only
the editor's `argv.json` and extensions.

| path under `~/.codeium/<channel>/`                                              | what it is                                               | audit                               |
| ------------------------------------------------------------------------------- | -------------------------------------------------------- | ----------------------------------- |
| `cascade/<cascade id>.pb`                                                       | one Cascade conversation, a sealed protobuf `Trajectory` | read, one session each              |
| `implicit/<id>.pb`                                                              | the implicit trajectory (below), sealed the same way     | `not-a-session:implicit-trajectory` |
| `user_settings.pb`                                                              | settings, an unsealed protobuf                           | not searched                        |
| `database/<hash>/<n>/MODEL_EMBED_<n>/embedding_database.sqlite`                 | the codebase index's embeddings                          | not searched                        |
| `memories/`, `windsurf/workflows/`, `brain/`, `code_tracker/`, `context_state/` | memories, rules, workflows, editor state                 | not searched                        |
| `ws-browser*/`                                                                  | the bundled browser and its profile                      | not searched                        |

## The sealed `.pb`

A Cascade file has a byte entropy of 8.0 bits per byte. It shows no protobuf,
gzip, zlib or zstd framing in the clear. It is sealed exactly as
AntiGravity's IDE seals `conversations/<id>.pb`
([AntiGravity-Session-File-Format.md](AntiGravity-Session-File-Format.md),
"The trajectory stores"):

- the cipher is AES-256-GCM;
- the file is a 12-byte nonce, then the ciphertext and its 16-byte tag, with
  no associated data;
- the key is the 32-byte constant compiled into the Codeium language server
  (`proto_saver.DiskSaver`), `trajectory::PB_ENCRYPTION_KEY`.

AntiGravity is built on the same language server, which is why the two formats
are sealed alike. Every Cascade and implicit file on the m4 host
authenticates under that key. The key is a vendor constant, not a user secret,
Keychain item or per-install key, so decrypting a file needs nothing of the
user's.

The plaintext is a `Trajectory` (`exa.cortex_pb`) with the field numbers
AntiGravity's `gemini_coder.Trajectory` uses:

- 1 is the trajectory id;
- 2 holds the repeated steps;
- 3 is generator metadata, which is not read;
- 6 is the cascade id;
- 7 is the `CortexTrajectoryMetadata`, whose field 1.1 and field 7 hold the
  workspace URIs.

Each step uses the numbers of `gemini_coder.Step`:

- `step_type` is field 1 and `status` field 4;
- `metadata` is field 5: `created_at` 1 (a `Timestamp`), `source` 3, and the
  answered `tool_call` 4 (`{id, name, arguments_json}`);
- the payload is the oneof member of the step type. On m4 these are:
  - `USER_INPUT` (14) → 19;
  - `PLANNER_RESPONSE` (15) → 20, with `response` 1 and `tool_calls` 7;
  - `CODE_ACTION` (5) → 10;
  - `VIEW_FILE` (8) → 14;
  - `LIST_DIRECTORY` (9) → 15;
  - `GREP_SEARCH` (7) → 13;
  - `RUN_COMMAND` (21) → 28;
  - `CHECKPOINT` (23) → 30;
  - `FIND` (25) → 34;
  - `COMMAND_STATUS` (28) → 37;
  - `ERROR_MESSAGE` (17) → 24;
  - `MCP_TOOL` (38) → 47;
  - the error details → 31.

`trajectory::read_protobuf` therefore decodes a Cascade unchanged. The
AntiGravity parser converts it, and the events are attributed to
`AgentType::Windsurf`. Windsurf writes no transcript mirror, so the AntiGravity
overlay (`brain/<id>/…/transcript_full.jsonl`) is not looked for, even though
`~/.codeium/windsurf/brain/` exists.

One step type is Windsurf's own on m4: `RETRIEVE_MEMORY` (34). Its payload,
field 43, holds only counters, no text. It records that Cascade consulted its
memories, which reach the model as context. It is ignored as
`injected-context` (`AntiGravityNoEventReason::InjectedContext`).

## The implicit trajectory

The file in `implicit/` wraps a `Trajectory` (its field 1) holding 451 steps on
m4. These steps are those of the host's three Cascades merged together. The
user-input and planner-response steps are the same in number (48 and 168), and
351 steps are `CLEARED` (status 5, content dropped). It is the "implicit"
context the language server keeps of what the user did, not a conversation of
its own: its turns are the Cascades' turns. The audit counts it as
`not-a-session:implicit-trajectory`
(`NonSessionStoreFile::WindsurfImplicitTrajectory`).

## The m4 corpus

The m4 host has 3 Cascades (110 KB, 919 KB and 1.9 MB) and one implicit file.
`ah session-file audit --agents windsurf` (2026-10-23) found:

| measure                                         | count |
| ----------------------------------------------- | ----: |
| sessions                                        |     3 |
| records (steps)                                 |   363 |
| converted                                       |   349 |
| ignored: `compaction-summary` (`CHECKPOINT`)    |     7 |
| ignored: `injected-context` (`RETRIEVE_MEMORY`) |     7 |
| unknown                                         |     0 |
| failures                                        |     0 |

## Writing

Agent Harbor does not write Cascades: `convert --to windsurf` is refused.
