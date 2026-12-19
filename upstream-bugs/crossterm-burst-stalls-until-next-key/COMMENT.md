---
kind: comment
repo: crossterm-rs/crossterm
issue: 1142
status: draft
url:
submitted:
# cspell:ignore FIONREAD neoliv
---

Still present in 0.29.0, and #1195 fixes it in a minimal reproduction. One data point for the design discussion: re-reading after a full read without checking `FIONREAD` first trades this stall for a different one.

**Reproduction.** A program that counts the key events `event::poll`/`event::read` deliver and prints the count after 500 ms without input. A Python driver runs it in a pseudo-terminal, writes N keys in one `write`, waits 2.5 s, then writes one more key. Linux 6.18, rustc 1.94.1, N = 4096:

| crossterm             | after the burst | after one more key |
| --------------------- | --------------- | ------------------ |
| 0.28.1                | 2048            | 3072               |
| 0.29.0                | 2048            | 3072               |
| 0.29.0, `use-dev-tty` | 4096            | 4097               |
| #1195 head (6dc006c)  | 4096            | 4097               |

So the stall is still in the latest release, and the #1195 head and the `use-dev-tty` source both deliver the whole burst before the next key.

**Re-reading without `FIONREAD` blocks.** Before #1195 we carried a local patch that remembered when a read filled the 1024-byte buffer and read the tty once more before the next `poll`, without checking how much was waiting. It fixed the case above, but with a burst of exactly 1024, 2048 or 4096 keys the extra read found nothing waiting and blocked on the (blocking) tty fd. The reader then delivered nothing at all, and `event::poll`'s timeout did not fire, until the next key arrived:

| N    | 0.28.1 | 0.28.1 + re-read after a full read | #1195 head |
| ---- | ------ | ---------------------------------- | ---------- |
| 1000 | 1000   | 1000                               | -          |
| 1024 | 1024   | **0** (blocked)                    | 1024       |
| 4096 | 2048   | **0** (blocked)                    | 4096       |

This supports neoliv's point above that the fd is blocking and the drain has to be bounded by `FIONREAD` rather than by `WouldBlock`. It may also be worth adding a burst of exactly `TTY_BUFFER_SIZE` to #1195's regression test, since that size separates the two approaches.

The counter and driver are about 90 lines in all; happy to attach them or open a PR adding them as a test if that helps.
