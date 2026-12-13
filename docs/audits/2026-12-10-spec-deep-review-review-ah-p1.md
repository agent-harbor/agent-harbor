# Spec deep review: review-ah-p1 (specs/Editor-Support/), 2026-12-10

<!-- cspell:ignore Windsurf PRDs approver sidecar typings finders -->

Run by the session `review-ah-p1`. Reviewed at `origin/agents` =
`85225edc199bd793ca6ec6db4e1463d5612666dd` (cited `@85225edc199b`). Method:
[Provisional-Issues.md](../../ah-lib/guides/Provisional-Issues.md) § "Check it before you file it", in light mode. Two
finder sub-agents, then two independent confirmer sub-agents, each given only the
claims and citations, not the finders' reasoning. Everything was read with `rg` and
`git show` at the tip. Nothing was built or run, and the specs were not edited.

The four documents are planned specs (`status: proposed`), but much of them is
already built: `ide-plugins/vscode`, `ide-plugins/nvim` (with a Vim 9 fallback) and
`ide-plugins/emacs` exist, and most milestones in
`milestones/Editor-Support/Editor-Support.milestones.org` are completed. So
"feasibility against today's code" includes the shipped plugins.

## Specs reviewed

| Spec                                          | Lines | Read by      |
| --------------------------------------------- | ----- | ------------ |
| specs/Editor-Support/Editor-Support.md        | 266   | both finders |
| specs/Editor-Support/VS-Code-Extension-PRD.md | 830   | finder 1     |
| specs/Editor-Support/Vim-Extension-PRD.md     | 790   | finder 2     |
| specs/Editor-Support/Emacs-Extension-PRD.md   | 736   | finder 2     |

## Totals

- 22 candidate findings (11 per finder).
- 14 sent for confirmation, all 14 upheld (7 of them with corrections).
- 6 issues filed as `provisional`. Two of them each merge two confirmed findings
  that describe the same defect in different PRDs, so 8 confirmed findings went
  into the 6 issues. Issue 4 waits on the owner's choice of write semantics and
  is `provisional (awaiting decision)`, with a `* Decision needed` section.
- Deferred: 6 confirmed findings over the cap, plus 8 not sent for confirmation.

## Filed (provisional)

| #   | Severity | Kind          | Issue                                                                                                                                                                                                                                        | Documents                                                                                                                    |
| --- | -------- | ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| 1   | high     | design        | [The task-switch stash is keyed by file basename, so two same-named dirty buffers overwrite each other](../../issues/2026-12-10-the-task-switch-stash-is-keyed-by-file-basename-so-two-same-named-dirty-buffers-overwrite-each-other.org)    | Vim PRD § Graceful refresh (line 359); Emacs PRD (line 344); API.md stash endpoints (lines 11945-11950)                      |
| 2   | medium   | mistake       | [The editor PRDs start the daemon with `ah webui --background`, a flag `ah webui` does not have](../../issues/2026-12-10-the-editor-prds-start-the-daemon-with-ah-webui-background-a-flag-ah-webui-does-not-have.org)                        | VS Code PRD lines 261, 495, 520, 543, 760; Vim PRD 308, 445, 692-694; Emacs PRD 298, 427; CLI/webui.md                       |
| 3   | medium   | contradiction | [The editor deep-link contract matches neither the URL-handler spec nor the extensions](../../issues/2026-12-10-the-editor-deep-link-contract-matches-neither-the-url-handler-spec-nor-the-extensions.org)                                   | VS Code PRD § URI Handler (526-531), use case 7; Vim PRD 431-433; Emacs PRD 416; overview 56, 266; Handling-AH-URL-Scheme.md |
| 4   | medium   | contradiction | [The editor specs promise editing of imported remote branches, but every import is read-only](../../issues/2026-12-10-the-editor-specs-promise-editing-of-imported-remote-branches-but-every-import-is-read-only.org)                        | overview 53, 56, 209-213, 233-235; VS Code PRD 282-286, 363, 398, 439, 799; API.md 6581; Cross-Machine-Branch-Sharing.md 30  |
| 5   | medium   | gap           | [The editor specs never define a task's branch, and many tasks have none](../../issues/2026-12-10-the-editor-specs-never-define-a-tasks-branch-and-many-tasks-have-none.org)                                                                 | overview 9, 52, 193-199; VS Code PRD 158; API.md 1676; CLI/README.md 185-200                                                 |
| 6   | medium   | gap           | [BranchFS saves in Vim and Emacs carry a branch-wide expected head that goes stale after a sibling save](../../issues/2026-12-10-branchfs-saves-in-vim-and-emacs-carry-a-branch-wide-expected-head-that-goes-stale-after-a-sibling-save.org) | Vim PRD 396-398; Emacs PRD 382-384; API.md 6559-6569                                                                         |

Before filing, each one was checked for duplicates against `issues/` at the tip and
against `audit-claim check`, and recorded with `audit-claim add` (area
`review-review-ah-p1`).

## Deferred, ranked

### Confirmed by an independent reader but over the cap

1. **medium, design.** Emacs PRD lines 440-442 make `C-c h` the default prefix. The
   Emacs Lisp conventions reserve `C-c LETTER` for users.
   `ide-plugins/emacs/agent-harbor.el` line 60 binds it in `global-map` at load time,
   with no opt-out. This probably blocks the planned MELPA submission (package-lint;
   not run).
2. **medium, design.** VS Code PRD Model B (lines 331-338 and 356-361) replaces a
   window's root BranchFS folder on every task switch, then runs a refresh sequence.
   VS Code's `updateWorkspaceFolders` restarts extensions when the first folder
   changes, or when a single-folder window becomes multi-folder (`@types/vscode`
   1.107.0, `index.d.ts` lines 13829-13833). That loses the switch state midway.
   Line 410 ("hot operation — no reload") holds for Model D only once the window is
   already multi-root.
3. **medium, contradiction.** The written re-root algorithm acts only on change
   manifest entries (overview line 104; Vim PRD lines 365-369 and 532; Emacs PRD line
   351). Read literally, unchanged buffers keep visiting the old branch path. That
   contradicts Vim PRD line 49 and Emacs PRD line 19. `kill` means save-then-revert in
   Emacs (line 346) but discard in Vim (line 361). The code re-points all clean
   buffers, so nothing in use writes to the wrong branch.
4. **low, contradiction.** `agentHarbor.sidebar.surface` has three defaults:
   - `both` at VS Code PRD line 497;
   - an undeclared `chat-only` value and "Default remains `both`" at line 253;
   - `webview` at line 812, which is also the code's default.

   Line 221 omits the `--enable-proposed-api` flag. Selecting `chat-sessions` on a
   build without the API leaves no Agent Harbor UI. The engine floor is `^1.95.0`
   at line 779 but `^1.107.0` in the code.

5. **low, stale.** Overview line 229 says the Linux/Windows retarget paths "remain
   characterization-gated power-user modes". The same overview says otherwise at
   lines 217 and 233-235, and so does VS Code PRD lines 288-291; M52 is completed and
   the endpoint returns an unconditional 410. Vim PRD line 329 and Emacs PRD line 320
   still describe the power-user mode. `ah editor launch --sandboxed` is a leftover.
   Issue `2026-12-10-the-retarget-behavior-reports-still-describe-a-live-probe-gated-rest-retarget-prototype-that-was-retired-in-may.org`
   (audit-claim 1272, filed by another review and not yet on `agents`) covers the
   sibling AgentHarborFS reports, not these lines.
6. **low, divergence/gap.** "Open in new instance":
   - Overview line 126 says the plugin calls `open_window(WindowOptions{...})`; the
     plugins shell out to `ah editor-mux open-new` and never pass `--placement`.
   - `mux-tab` and `mux-window` (Vim PRD line 456, Emacs PRD line 435) can't be told
     apart: `WindowOptions` has no field for it.
   - Overview line 129 names `agent-harbor-open-in-new-frame`; the Emacs PRD and the
     code use `agent-harbor-open-in-new-instance`.
   - Not confirmed: the kitty adapter ignores the command to run, and Emacs runs
     `emacsclient -n .` instead of `-t`.

### Not sent for confirmation (finder-only, unverified)

7. VS Code PRD line 486 cites `POST /api/v1/sessions/<id>/terminal`. API.md line 1828
   defines it as a WebSocket (`WS ... ?mode=rw|ro`).
8. Problems with the shared resume and status rule (overview line 43, marked
   implemented):
   - it omits `paused_by_budget`;
   - it lists `pending`, which is not a session status;
   - the `cancelled` → Failed amendment (Session-Activity-States.md lines 720 and 741)
     names no approver;
   - the resume-action amendment (Session-Activity-States.md line 720, "amended
     2026-11-14 when building it") also names no approver;
   - Session-Activity-States.md line 739 has Emacs and Neovim write the status in
     lower case, while overview line 42 says `Stopped` / `Interrupted`.
9. VS Code PRD re-baseline (stale text):
   - lines 304-306 say the provider is registered `isReadonly: true`;
   - open question 2 at line 822 is answered by API.md lines 6555-6562;
   - the "Confirmed gap" risk at line 816 is closed;
   - `webui/shared` extraction is described as future work, but M0 is complete;
   - line 769 says Agent HQ is untested, but `chat-sessions.e2e.ts` exists;
   - `status: proposed` with "once this PRD is approved" (line 802), yet most
     milestones are complete and no approver is recorded.
10. Testing-layer contradictions:
    - overview line 155 says "no mock REST surface", but VS Code PRD lines 576 and 700
      use `webui/mock-server`;
    - Layer 3 is defined as a real LLM in the overview (line 178) but as a real daemon
      in the PRDs (VS Code 758-760, Vim 633-635, Emacs 634-636);
    - the `just ide-test-*` recipes don't exist;
    - the Layer-1 mechanism is generated Lua in the Vim PRD (line 536), a JSON-RPC
      sidecar in the Emacs PRD (line 483) and a node/bun sidecar in the overview
      (line 147), and no runtime dependency is declared;
    - `webui/shared/viewmodel`, `ide-plugins/vim` and the codegen paths don't exist.
11. BranchFS URI grammar is not defined in one place:
    - `agentharborfs://branches/<id>/` in VS Code, `agentharborfs://<id>/` in the Neovim
      previews, `agent-harbor://branch/<id>/` in the overview (line 66) and the Vim and
      Emacs PRDs;
    - the PRDs' "base/diff variants" are undefined;
    - the in-editor parsers accept only a path-less `fs/branch/<bid>`;
    - share tokens are carried in URIs or buffer names (VS Code `shares/<token>` at PRD
      line 312; Neovim `share/<token>/...`), against API.md lines 6581-6585 and
      Cross-Machine-Branch-Sharing.md line 131.
12. `agentHarbor.onSwitchModified` (VS Code PRD line 332) has no values, no default and
    no settings-table row. The command id is `openTaskInNewInstance` in overview line
    129 but `openTaskInNewWindow` in PRD line 516. The default keybindings (PRD lines
    95 and 513-517) clash with built-in VS Code shortcuts.
13. Emacs task-prompt `@` completion with `EDITOR=emacsclient` reusing a frame
    (Emacs PRD lines 205-207 and 226-228, marked implemented): the client environment
    with `AH_PROMPT_WORKSPACE` never reaches a reused frame, so completion runs in the
    temp directory.
14. Vim PRD API and consistency slips:
    - `vim.lsp.util.make_workspace_params` (line 375) builds workspace-folder params,
      not file-change events;
    - gitsigns is listed under Vim 9 (line 508);
    - Vim 9 task entry is described as both a plain-split fallback (line 509) and
      omitted (line 28);
    - `gd` is bound twice (lines 115 and 419);
    - the module root is `ide-plugins/vim/` at lines 263 and 288 but
      `ide-plugins/nvim/` at line 644.

## What could not be checked

- Nothing was run (light mode: no builds, tests or dev shells). Every finding is
  inferred from reading; each issue's `* Confirmation` says what would demonstrate
  it.
- External facts needing the network or local installs: VS Code release dates and
  the Agent HQ issue, the VS Code bases of Cursor and Windsurf, webview
  `getUserMedia` for voice input, package-lint/MELPA behaviour, and the emacsclient C
  source. The `updateWorkspaceFolders` behaviour was read from the cached
  `@types/vscode` 1.107.0 typings.
- Whether agent filesystem writes (not only snapshots) move the BranchFS head. This
  decides how often issue 6 bites during supervision.
- The lazy FUSE import path was not read during the review. It was checked
  afterwards and is read-only too: `create_lazy_import` registers the branch
  under the same BranchFS mutation guard, and `ImportedBranchFs::open` refuses
  writes with `EROFS`. Issue 4 says so.
- Windows and macOS specifics of the plugins.
- Whether the scenario library conforms to Scenario-Format.md, and the SSE card
  vocabulary.
- No search of whole git history (light mode), so resolved issues in history were
  not checked. De-duplication covered `issues/` at the tip and audit-mgr's claim
  ledger.
