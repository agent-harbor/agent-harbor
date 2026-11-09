# codex's composer draft: is there a store the capture can read?

Measured 2026-11-09 on codex 0.165.0 in the lab (`lab/idle-prompt-lab.sh up codex`,
scratch `CODEX_HOME`, scenario mock, no provider).

## Method

Typed an unsent draft (one row, and two rows joined by Ctrl-J) at the idle
prompt, waited 12 s, and searched every file under `CODEX_HOME` (including the
SQLite `-wal` files) for the text. Repeated after a SIGTERM to the TUI's exact
pid, and after Ctrl-C. Also listed the app-server protocol
(`codex app-server generate-json-schema`) and the binary's symbols.

## Findings

- While the draft sits in the composer, no file holds it: not `history.jsonl`,
  not the five SQLite stores (`state_5`, `queue_1`, `goals_1`, `logs_2`,
  `memories_1`), not their WALs. `queue_1.sqlite` holds messages submitted
  while a turn runs, not the composer.
- After SIGTERM to the TUI the draft is not on disk either: it is lost.
- The app-server protocol has no composer or draft method (the word appears
  only in `showInComposerWhenUnlinked`). `ComposerDraft` and `StartupDraft` in
  the binary are in-memory TUI types.
- Ctrl-C on a non-empty composer clears it and appends the whole text, newlines
  intact, to `history.jsonl` (`"first row of a draft\nsecond row of a draft"`).
  It is a keystroke that changes the agent's state, not a store the capture can
  read; recorded as a possible later option (decision for the manager).
- The idle composer shows the placeholder `Ask Codex to do anything` (both idle
  fixtures), which a screen read takes for typed text.

## Decision applied (option 2)

No readable store, so `DraftSource::EmptyOnly { placeholder }` for codex: an
empty composer (bare glyph or the placeholder) is an empty draft, and any other
text is `Draft::Unreadable`, reported with `ah session restart-capture <id>
--draft` and never restored truncated. Tests: `tests/draft.rs`
(`a_codex_*`, `the_codex_placeholder_*`), each seen to fail with the rule off.

## Empty first row (adversarial review finding)

A draft can start with a newline (Ctrl-J first). Measured screens (80x40 pane):

- idle: `› Ask Codex to do anything`, a blank row, two footer rows (model line,
  `← for agents · ? for shortcuts`);
- bare glyph after clearing, or spaces: `›`, a blank row, one footer row;
- `Ctrl-J` then `hello`: `›`, `hello`, a blank row, one footer row;
- two `Ctrl-J` then `hello`: `›`, a blank row, `hello`, a blank row, the footer;
- two `Ctrl-J` alone: `›`, three blank rows, the footer.

So the composer is empty only when, below the input row, blank rows are
followed by contiguous footer rows with no blank row after text
(`footer_only_below`); a bare glyph over text is a draft. The same hole is
closed for composers between rules (`read_screen_draft`).
