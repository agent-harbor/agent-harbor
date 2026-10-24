# Agent screen fixtures (milestone AL19)

Invented screens, shaped like the real ones and cited in the parsers
(`crates/ah-account-limits/src/screens/`): what `claude -p /usage` prints,
the Codex app server's `account/rateLimits/read` answer, and the text grid a
terminal emulator holds after Claude Code `/usage`, Codex `/status` and
Gemini CLI `/model`. Every value is invented. The email
`screen-fixture-al19@example.com`, the organization `Fixture Org AL19` and the
account id `account-fixture-al19-0001` are seeded markers: no parse outcome
may carry them (`tests/agent_screens.rs`).

All of them were "captured" at 2026-10-24T10:00:00Z with the agent's local
time zone UTC, except `claude/p_usage_sofia.txt`, captured in Europe/Sofia
(UTC+3).
