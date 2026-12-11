# crossterm: a burst over 1 KiB stalls until the next key

<!-- cspell:ignore FIONREAD -->

crossterm's Unix event source (the default `mio` source) reads the terminal
1024 bytes at a time, returns the first parsed event, and waits for the next
readiness event; the terminal is registered edge-triggered, so the rest of a
larger burst stays unread until more input arrives. Agent Harbor's live
recorder hit it: a typed note followed by Enter reached the agent in pieces,
with the Enter glued to the note's tail (fixed locally in 6662a0c334 by a
vendored patch, `vendor/crossterm`; see
`issues/2026-11-06-the-live-recorder-forwards-typed-input-one-key-per-write-so-an-enter-after-a-typed-note-becomes-a-line-break.org`).
That patch has a defect of its own, which this entry also measured:
`issues/2026-12-09-the-vendored-crossterm-patch-blocks-the-reader-after-a-burst-of-exactly-a-multiple-of-1024-bytes.org`.

## Upstream

Already reported: crossterm-rs/crossterm#1142 (open), with a fix in
crossterm-rs/crossterm#1195 (open, `FIONREAD`-bounded drain). So the
submission is `COMMENT.md` on #1142: the bug is still in 0.29.0, #1195's head
passes this reproduction, and an unbounded re-read blocks on exact multiples
of the buffer size. Related, not filed by us: openai/codex#61479 (the same
stall in Codex's TUI) and openai-oss-forks/crossterm#16 (another drain
patch).

## Files

- `Cargo.toml`, `src/main.rs`: counts the key events crossterm delivers; prints the count
  after 500 ms without input.
- `drive.py`: runs it in a pseudo-terminal, writes N keys in one write, then
  one more key, and reports both counts.
- `reproduce.sh`: builds the counter against crossterm 0.28.1, 0.29.0, 0.29.0
  with `use-dev-tty`, and the #1195 head, and drives each with N = 4096.
  Needs cargo and python3; builds in a temporary directory.
- `observed-output.txt`: the output of `reproduce.sh` and of the
  exact-multiple runs the comment cites (Linux 6.18, rustc 1.94.1,
  2026-12-09).
