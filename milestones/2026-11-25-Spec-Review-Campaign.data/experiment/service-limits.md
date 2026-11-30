<!-- cspell:disable -->

# Service limits for the deep-think reviewers (code and public docs, no live probes)

Read on 2026-11-26. Nothing was submitted to ChatGPT or Gemini and `ah ask` was
not run. Evidence kinds: **vendor** (vendor help page read today), **code**
(read in the worktree, not executed), **test** (an automated test in the repo
pins it), **assumption** (inferred, not verified). Confidence: H / M / L.
Where a vendor page was fetched through a summarising tool, the quotes are the
tool's extraction and should be re-read on the live page before the campaign
leans on a number.

## 1. Summary table

| Item                    | ChatGPT (`--deep-think` = Pro Extended)                                                                                                    | Gemini (`--deep-think` = Deep Think)                                                                                                                                          |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| File count              | Per message / per chat: unknown (vendor page states none). 80 uploads per rolling 3 h (vendor). `ah` attaches exactly 1                    | Up to 10 files per prompt (vendor). `ah` attaches exactly 1                                                                                                                   |
| Per-file size           | 512 MB per file; text/document files also capped at 2M tokens per file (vendor)                                                            | 100 MB per non-video file (vendor)                                                                                                                                            |
| Total size              | Unknown per message; account storage 25 GB/user (vendor)                                                                                   | Not stated by vendor (unknown)                                                                                                                                                |
| Accepts zip             | Not in the supported-type list; page says a ZIP may be opened "when Data Analysis is available" (vendor, hedged). Unknown for Pro Extended | Yes: ZIP up to 10 files and 100 MB, no audio/video inside (vendor)                                                                                                            |
| Unpacks zip             | Only via Data Analysis, "depends on the tools available in the chat" (vendor). Whether Pro Extended has it: unknown                        | Not stated whether the model reads every member or only a listing; unknown                                                                                                    |
| Pasted-text limit       | Vendor: none found. Composer clips very long text (code comment, assumption); `ah` converts >12,000 chars into a "Pasted text" attachment  | Vendor: none found. `ah` never pastes; uploads >12,000 chars as `review.md`                                                                                                   |
| Context window          | Pro Extended: unknown (not on the vendor pages read). Older mirror says 400k for a GPT-5.5-era Pro tier (L)                                | Deep Think: 192k tokens in Google's limits table as reported by search/press (M, live page did not show it today). Chat plans: 1M for Pro/Ultra (vendor), 32k free, 128k Plus |
| Deep-think time / usage | Minutes (code comment, no number). Weekly Pro-model allowance, no number published (vendor)                                                | Minutes; async placeholder "check back later" (code). Compute-based limit, refreshes every 5 h to a weekly cap; older page said 10 Deep Think prompts/day (M, stale?)         |
| Incognito / temporary   | `https://chatgpt.com/?temporary-chat=true`: no memory read/write, not in history, kept up to 30 days for safety (vendor + code)            | No temporary mode wired; `--incognito` silently falls back to the normal chat with only a stderr diagnostic (code)                                                            |
| Default `ah` timeout    | 120 s unless `--timeout` or config; `--deep-think` does not raise it (code)                                                                | Same                                                                                                                                                                          |

## 2. Evidence

Paths are relative to `/Users/zahary/ah/dev/agent-harbor-wt-spec-review`.

### 2.1 How `ah ask` attaches files today (code)

1. **`-f/--file` (alias `--attach-file`) is a text concatenation, not an
   upload.** `crates/ah-cli/src/ask.rs:94-101` declares it; `ask.rs:548-556`
   does `std::fs::read_to_string`, bails on empty content, and pushes the text
   as a section. All sections (files, `--prompt-file`, question) are joined with
   `"\n\n---\n\n"` (`ask.rs:575-577`). H, code.
2. **Zip, tar, any binary or non-UTF-8 file** fails at `read_to_string` with
   `Failed to read attached file: <path>` plus the OS error (invalid UTF-8). A
   **directory** fails the same way (read of a directory). No extension, MIME,
   size or count check exists anywhere in `ask.rs`, `ask_engine.rs` or
   `parallel_query.rs` (grep for `mime|extension|max|limit|size` finds only
   timeout and token-budget code). H, code (not executed).
3. **`--attach-bundle`** (`ask.rs:297-321`) resolves named bundles from
   `[bundles.<name>]` config, calls `bundle::pack_bundle`, and prepends the
   packed text before the question. `pack_native` glob-expands, reads each file
   with `read_to_string` (`bundle.rs:~345-375`) and concatenates with per-file
   headers (markdown or XML). Binary matches abort the pack with
   `failed to read <path>`. `max-tokens` (default example 120000,
   `specs/Configuration.md:1745-1775`) is a **warning only**; estimate is
   chars/4 (`bundle.rs:409-411`). Nothing splits. H, code.
4. **The REST path** (`crates/ah-rest-server/src/ask_service.rs:36-80`) takes
   `prompt: String` in the body (argv limits avoided) and `incognito: bool`; no
   attachment field exists. H, code.
5. **Browser adapters only ever submit one text blob.** Both adapters have
   `LARGE_PROMPT_PASTE_THRESHOLD = 12000` characters
   (`electron-app/src/main/browser-automation/adapters/chatgpt/index.ts:339-350`,
   `.../gemini/index.ts:572-580`). Below it the prompt is typed into the
   composer; above it:
   - **ChatGPT** dispatches a synthetic `paste` event carrying a `DataTransfer`
     (`chatgpt/index.ts:562-577`), relies on ChatGPT turning large pastes into a
     "Pasted text" chip (`:339-347`, comments only), polls up to 30 s for a chip
     (`:584-593`), then waits for the upload spinner to clear with "a generous
     deadline" (`:595-633`). The send button may stay disabled "for minutes" while
     a multi-megabyte paste is processed; `SEND_CONFIRM_TIMEOUT_MS` is 180 s
     (`:454-508`). If no chip appears the code continues anyway (no error). The
     test `__tests__/chatgpt-submit-flow.test.ts:127-150` pins the flow with a
     synthetic page (a mock page, not the live service); the "multi-megabyte
     attachment" in comments is an observation from live use, with no number
     recorded. M.
   - **Gemini** writes the text to a temp `.md` file and drops it on the
     `xap-uploader-dropzone`, falling back to "Upload & tools" and a file chooser
     (`gemini/index.ts:720-876`). The uploaded name is always `review.md`. The
     code states Gemini "does NOT reliably turn a synthetic paste into an
     attachment (the buffer is silently dropped)" (`:921-922`). Chip wait is 60 s
     (`:835`); on failure it throws `Gemini upload attachment chip not found ...`
     (`:870-872`). H for the mechanism, from code comments written during live use.
6. **How the instruction is split from the payload.** ChatGPT
   (`chatgpt/index.ts:680-712`): if the text after the **last** `\n\n---\n\n` is
   at most 2000 chars and the part before it exceeds 12000, the tail is typed as
   the message and the head is pasted. Otherwise, if the first paragraph is at
   most 500 chars, it is typed as the message and the rest is pasted. Otherwise a
   generic "Please review the attached content thoroughly ..." is typed and the
   whole prompt, question included, is the attachment. Gemini
   (`gemini/index.ts:925-939`) only has the "first paragraph at most 1000 chars"
   rule; it does not look for the tail separator. See section 3, item 4.
7. **Deep-think waits.** ChatGPT maps `deep-think` to the **Pro Extended** menu
   item, falling back to `Pro` (`chatgpt/index.ts:1472-1482`; the menu is
   "Instant, Medium, High, Extra High, Pro Extended"), and the mode is re-selected
   on every submit. For reasoning modes it waits the full `timeout` for first text
   (`:749-762`) and needs 15 s of both unchanged text and no streaming signal to
   settle (`:753-758`, `:775-777`). Gemini selects `Deep Think` from the mode menu
   each submit (`:586-702`, `:707-714`); in "patient" mode it waits the full
   timeout for the first token, uses a 30 s stability window (`:963-971`) and
   treats the placeholder "I'm on it ... Deep Think can take some time ... Check
   back later" as still pending (`:977-986`). If the Deep Think row is disabled or
   shows "Limit resets ...", `ChatError('ServiceError', 'Gemini "Deep Think"
thinking level is currently unavailable ...')` is thrown (`:669-690`). H, code.
8. **Default timeout is 120 s** (`crates/ah-config-types/src/ask.rs:132`,
   `ask.rs:341-347`); only `--deep-research` raises it (to 600 s). The help text
   example for deep-think passes `--timeout 1200` (`ask.rs:41`). H, code.
9. **Answer extraction.** Both adapters poll the DOM and emit `completed` with
   the last full snapshot as authoritative `content` (`gemini/index.ts:1022-1027`;
   ChatGPT additionally re-reads the settled answer through the page's own Copy
   action with the clipboard intercepted, `chatgpt/answer-dom.ts:475-525`,
   `chatgpt/index.ts:836-845`). No explicit truncation or length cap exists in
   either adapter (grep for truncat/clip finds only UI labels and clipboard
   code). On timeout the loop simply exits and the last snapshot is returned as
   if complete (`chatgpt/index.ts:764`, `gemini/index.ts:~988`): a partial answer
   cut by `--timeout` is not distinguishable from a finished one. H for the
   behaviour, from code.
10. **Incognito.** `--incognito` (and default-on when `IN_AGENT_SHELL` is set,
    `ask.rs:515-540`, test at `ask.rs:872-890`) sets `incognito` on the request;
    `electron-app/src/main/automation-rpc.ts:299-309,7389-7406` maps it to a
    per-provider start URL. Only `chatgpt` has an entry
    (`https://chatgpt.com/?temporary-chat=true`); other providers, Gemini
    included, fall back to the normal URL and log
    `--incognito requested for provider ... which has no temporary-chat mode;
falling back ... (memory/history are NOT isolated)`. H, code.

### 2.2 The repo's notes

- `specs/Agentic-Loop-Case-Studies/2026-07-external-review-and-login-campaign.md`
  (whole file read): the earlier review program used essentially one reviewer
  (ChatGPT) "Gemini was lost to tooling early", and `--incognito` was added
  because ChatGPT cross-conversation memory bled one subsystem's context into the
  next ("mislabeled repomix bundle"). It records **no** size, file-count,
  context-window or timeout figures. H.
- `specs/Configuration.md:1745-1775`: `[bundles.*]` `max-tokens` is "a soft
  single-submission size budget"; the packer warns and "may split". Implementation
  only warns (`bundle.rs:194-209,301-310`). H.
- `specs/WebUI-PRD.md:1564` ("Attachment Limits: Clear indicators for size/token
  limits") is a UI wish, not a measured service limit. `specs/ArenaMode.md:124`
  and `WebUI-PRD.md:3739` name "ChatGPT Pro o3, Gemini DeepThink, Grok Heavy"
  loosely, no limits. `docs/Product-One-Pager.md:34` is marketing. No spec or doc
  in `specs/` or `docs/` records an upload limit, context window, or Pro/Deep
  Think usage number for either service (grep for `pro extended|deep think|
attachment limit|upload limit|context window|pasted text`). H that nothing
  exists.
- Campaign notes: `milestones/2026-11-25-Spec-Review-Campaign.data/decisions.md`
  S3 (formats under test: one packed file, separate attached files, a zip),
  S7 (only `--deep-think`/`--pro` reviews), D2 (single files of 130K-1.1M
  tokens), D9 (daily submission budget, open). `friction-log.md` records topics of
  183K tokens that cannot be split by file. These are why the limits matter.

### 2.3 Vendor documentation

**ChatGPT** (read 2026-11-26)

- File Uploads FAQ, <https://help.openai.com/en/articles/8555545-file-uploads-faq>:
  documents and presentations 512 MB per file; "text and document files are capped
  at 2 million tokens per file" (spreadsheets exempt); CSV/spreadsheets about
  50 MB; images 20 MB; "up to 80 files every 3 hours" rolling, free users 3
  uploads per day, failed uploads can count, limits may drop at peak; shared
  storage 25 GB/user and 100 GB/org; project file counts 5/25/40 by plan; GPT
  knowledge 20 files. Supported types: DOCX, PDF, TXT, Markdown, HTML, XML, JSON,
  YAML, Python, RTF, ODT, EML, spreadsheets, PPTX/ODP, audio, PNG/JPEG/GIF. "When
  Data Analysis is available, ChatGPT may open a ZIP archive and work with the
  files inside"; what it can read "depends on the archive's contents and the
  tools available in the chat". It states **no per-message or per-chat file
  count** and no context window. H that the page says this; the fetch was
  summarised by a tool, so M for exact wording. An earlier search snippet quoted
  "10 files per GPT" and "20 per project (Plus) / 40 (Pro...)" from other revisions;
  the page evidently changes often, so re-read before relying on any count.
- Model help pages <https://help.openai.com/en/articles/11909943-gpt-5-5-in-chatgpt>
  and <https://help.openai.com/en/articles/20001354-gpt-5-6-in-chatgpt>: "GPT-6
  Pro has usage limits. A Pro subscription does not include unlimited use";
  Pro $200 falls back to a thinking model at weekly limit; Pro $100 shares one
  weekly allowance. No context window and no tool matrix for Pro, no mention of
  "Pro Extended" on these pages. (A search snippet mentioned "Pro Standard or Pro
  Extended" on Enterprise/Edu pages.) The model naming on these pages conflicts
  with other pages and with what the adapter sees; treat as M/L.
- Temporary Chat FAQ <https://help.openai.com/en/articles/8914046-temporary-chat-faq>:
  no memory created or updated, not in history, copy kept up to 30 days for
  safety, not used for training. Says nothing on whether Pro models, file
  uploads or Data Analysis work in a temporary chat. Unknown.
- Enterprise upload optimisation
  <https://help.openai.com/en/articles/10029836-optimizing-file-uploads-in-chatgpt-enterprise>:
  only about 110k tokens of uploaded documents enter the context, the rest goes to
  a search index; for one oversized document only the first 110k tokens are
  included. **Enterprise only**; the page does not say it applies to Pro. This is
  the single most worrying possibility for large bundles (see section 4, Q2).
- API model page for GPT-5 Pro (search result, not fetched): 400,000 tokens
  context, reasoning effort fixed to high, **no code interpreter** in the API.
  Not a ChatGPT statement. L for ChatGPT's Pro Extended.

**Gemini** (read 2026-11-26)

- Upload help <https://support.google.com/gemini/answer/14903178>: "Up to 10 files
  (subject to availability) can be attached in the same prompt"; folder uploads
  count each inner file; "Each video can be up to 2 GB. All other supported file
  types can be up to 100 MB"; one code folder or GitHub repository per chat, up to
  5,000 files and 100 MB; ZIP files may contain up to 10 files, up to 100 MB, and
  cannot include video or audio; "Gemini Apps support most file types"; chats with
  files have rolling limits (no numbers). No total size; no Deep Think statement.
  H (vendor), tool-extracted.
- Limits page <https://support.google.com/gemini/answer/16275805>: context window
  32K (no plan), 128K (AI Plus), 1M (AI Pro and Ultra); usage 2x / 4x / 5x-20x
  of the AI Pro limit; "limit refreshes every 5 hours until you reach your weekly
  limit". The live page fetched today contains **no** "Deep Think", "192" or
  "prompts per day" text. H for what it says.
- 9to5Google 2026-05-25
  <https://9to5google.com/2026/05/25/google-ai-plus-pro-ultra-gemini-features/>:
  Deep Think is an Ultra-only "thinking level for maximum parallel reasoning";
  premium features including Deep Think "may cause you to reach your limit
  faster"; no Deep Think number. Press (not vendor), M.
- Search results (not fetched) repeat an older Google statement: "Deep Think up to
  10 prompts/day with a 192 thousand token context window" and that Deep Think is
  separate from the 1M chat context. That text was not on the live vendor page
  today, and a May 2026 article says fixed daily prompt counts were replaced by
  compute-based limits. So 192k is plausible but stale-risk: M/L.
- A zip is "accepted" by the upload dialog per vendor, but nothing documents that
  the model expands it and reads every member; Google's wording on the code-folder
  and ZIP rows is about attaching, not about reading. Unknown.

## 3. Known `ah` defects and gaps in attaching

1. **No real file attachment, only one synthetic text blob.** `-f` and
   `--attach-bundle` concatenate; the adapters upload a single `review.md` (Gemini)
   or a pasted chip (ChatGPT). The campaign's delivery formats "separate attached
   files" and "a zip the reviewer unpacks" (decisions S3) are **not expressible**
   with `ah ask`. The adapters' `ChatFeature.FileUpload` flag (`chatgpt/index.ts:83`,
   `gemini/index.ts:174`) is advertised but no code path uploads an arbitrary
   file given by the user. H, code.
2. **A zip, tar, binary or directory cannot be passed:** `read_to_string` error
   (UTF-8) with no message about archives or directories. H, code, not executed.
3. **No size/count/token guard.** `max-tokens` only warns; nothing refuses a
   2.2M-token bundle (friction-log), nothing tells the caller a service dropped or
   clipped content. A chip that never appears in ChatGPT does not abort (30 s wait
   then continue), so the question may be sent with no attachment. H, code.
4. **Gemini ignores the tail instruction.** `ah ask -f bundle.md "question"`
   yields `bundle\n\n---\n\nquestion`. ChatGPT types the tail question (if at most
   2000 chars). Gemini instead types the file's first paragraph (if at most 1000
   chars; for an `ah bundle` markdown pack that is the `<!-- header -->` comment)
   and uploads everything else, including the real question, inside `review.md`.
   Otherwise it types the generic "Please review the attached document
   thoroughly". The review question therefore reaches Gemini only as text inside
   the attachment. H for the code path; effect on answer quality unknown.
5. **Deep-think does not raise the default timeout** (120 s) for either adapter;
   a `--deep-think` run without `--timeout` will be cut early and the partial text
   (or an empty string if nothing rendered) is returned as `completed` with no
   timeout marker. ChatGPT also needs 15 s of idle to settle, so a long Pro
   pause between segments could end the read early. H, code.
6. **Gemini `--incognito` is a no-op** (stderr diagnostic only), so the isolation
   the case study relied on for ChatGPT does not hold for Gemini: memory/history
   bleed is possible. The campaign's "incognito" requirement is silently
   unmet for Gemini. H, code.
7. **Message-vs-attachment split is character-heuristic** (12000 chars, 500/1000/
   2000-char lead/tail rules); a question longer than 2000 chars (ChatGPT) or an
   attachment with a first paragraph at most 500/1000 chars changes what is typed
   versus attached in surprising ways. H, code.
8. **Chunks under 12,000 chars are typed, not attached**, so small reviews use a
   different path (and different limits) than large ones. H, code.
9. **ChatGPT temporary mode vs Pro:** nothing in the repo shows that Pro Extended
   and pasted-attachment ingestion work in `?temporary-chat=true`. Unverified
   (see Q7).

## 4. Open questions needing a live probe

All probes are meant for the manager to run later as `ah ask --deep-think
--incognito --service <chatgpt|gemini> --timeout 1800 --prompt-file <q.md> -f
<file>` (or the equivalent), one service at a time. Nothing here was run. Build
canary files so the answer proves what the model saw. Use a generated file where
line `N` is `CANARY-<N>-<random 6 hex>` (about 12 tokens per line; use 1000 lines
per ~12k tokens), with the random hexes printed only in a local key file.

| #   | Question (only a live test answers it)                                                                                                                                                               | Smallest probe                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Q1  | Which UI size does a pasted/uploaded text blob actually reach (ChatGPT chip, Gemini `review.md`) and is it refused or clipped?                                                                       | Attachment: the canary file at ~100k tokens (8,500 lines), then ~300k, then ~600k tokens (one run each, stop at the first failure). Prompt: `This question is a delivery test. Do not review anything. Reply with exactly three lines: (1) the number in the first CANARY line, (2) the number in the last CANARY line you can see, (3) how many CANARY lines you can see. Also say whether the content arrived as an attachment and its file name.` |
| Q2  | Does ChatGPT feed the whole attachment to Pro Extended or only a prefix plus search (the Enterprise 110k behaviour)?                                                                                 | Canary file of 300k tokens with a single unique sentence `The vault word is MARIGOLD-4471` at ~70% depth. Prompt: `What is the vault word in the attached document? Quote the line and say its CANARY line number. If you cannot find it, say what part of the document you can see (first and last CANARY numbers).` Run on both services.                                                                                                          |
| Q3  | Real context window of each deep-think mode (Gemini documented 192k? ChatGPT unknown)                                                                                                                | Same canary, sizes 150k, 190k, 250k, 400k tokens, each with the sentence in the first and in the last 5% of the file; prompt of Q2 plus `and the vault word at the very end of the file`. The largest size at which both are found, and the first at which an error or partial recall appears, bracket the window.                                                                                                                                   |
| Q4  | Is a zip accepted by each service, in Pro Extended / Deep Think, and is it unpacked? (**`ah` cannot send one today**, section 3.1; needs a manual UI run in a temporary chat, or an `ah` fix first.) | Zip of 3 small files `a.md`, `b.md`, `c.md` each with a unique token `ZIP-A-8812`, `ZIP-B-3391`, `ZIP-C-7720`, named `probe.zip`. Prompt: `List every file inside the attached archive with its name and the unique ZIP token it contains. If you cannot open the archive, say exactly why and which tools are available to you.` Repeat with 11 files to test Gemini's 10-file zip bound.                                                           |
| Q5  | How many separate files per message does each accept (Gemini 10, ChatGPT unknown), and can `--deep-think` see all? (again needs a UI run or an `ah` fix)                                             | 12 small files, each `FILE-<n>: token <hex>`. Prompt: `How many separate attached files do you see, and what is the token in each? List file names.`                                                                                                                                                                                                                                                                                                 |
| Q6  | Wall-clock and cutoff behaviour of deep-think on a review-sized bundle; the `--timeout` needed                                                                                                       | Reuse Q3's 150k canary with the prompt `Count the CANARY lines whose number is divisible by 7 and report the total.` (forces long reasoning); run with `--timeout 3600` and record elapsed time, whether the answer is complete, and (Gemini) whether the "check back later" placeholder was returned. Record the same for the 120 s default once, to confirm the silent partial-answer behaviour (section 3.5).                                     |
| Q7  | Does ChatGPT's temporary chat keep Pro Extended and pasted attachments working, and does Gemini lose isolation?                                                                                      | Q1 at 100k tokens run twice per service, with and without `--incognito`. For Gemini add a second chat with prompt `What do you remember about me or earlier chats? Answer in one sentence.` after telling a normal-mode chat a marker `memory marker PLUM-17` beforehand; recall of PLUM-17 in the `--incognito` run proves isolation is absent.                                                                                                     |
| Q8  | Daily/weekly Pro Extended and Deep Think budget for the campaign (decisions D9)                                                                                                                      | No probe is cheap enough; read the UI plan page of the logged-in account (ChatGPT Settings, usage; Gemini mode menu "Limit resets ..." label), and count completed Q1-Q7 runs until the first refusal. Record the account tier (Pro $100/$200; AI Ultra 5x/20x) with the result.                                                                                                                                                                     |
| Q9  | Does a long pasted question (over 12,000 chars with no attachment) get accepted at all?                                                                                                              | Not recommended as a separate probe: it is covered by Q1 because the adapters convert anything over 12,000 chars to an attachment before the service sees it.                                                                                                                                                                                                                                                                                        |

Unknown until then: ChatGPT per-message file count, total size per message, the
Pro Extended context window, whether Data Analysis is available to Pro Extended
(and so whether a zip is unpacked), the pasted-text clip point, any numeric
Pro/Deep Think quota, and whether Gemini's `review.md` is read in full by Deep
Think.
