<!-- cspell:disable -->

# Operator questions (attach-feature@spec-review, 2026-11-26)

Each question below is answered on `feat/ask-real-attachments` with the most
conservative reading. The amendment is in `specs/CLI/ai-workflow.md`
§ "Planned Changes: Real File Attachments and Truthful Timeouts for `ah ask`" (Status: Proposed).

1. **Flag name.** I added a new repeatable `--upload <FILE>` and kept `-f` /
   `--attach-file` meaning "concatenate text". The alternative is to change what
   `--attach-file` means. I left it alone because renaming would change existing
   callers' behaviour. Is `--upload` the name you want?
2. **ChatGPT `max-files` default: 10.** OpenAI states no per-message count
   (only 80 uploads per 3 h). I copied Gemini's 10 as an assumption. Keep it,
   raise it, or leave it unset?
3. **ChatGPT `accept-zip` default: false.** ZIP is not on OpenAI's
   supported-type list, which only hedges that Data Analysis "may" open one.
   With `false`, a zip to ChatGPT is refused before submission. The manager can
   set `[ask.upload-limits.chatgpt] accept-zip = true` to probe it. Should the
   default be `true`?
4. **Providers that refuse `--upload`.** The prototype refuses `claude`,
   `grok`, local agents and `--deep-research`, because no adapter path for them
   is designed. Is it acceptable that those stay refused for now?
5. **Question length with `--upload`.** A typed question over 12,000
   characters is refused rather than turned into an extra adapter-made
   attachment, which would change the file count the caller asked for. Is that
   right?
6. **Timeout default for `--deep-think`.** I did not change it (it stays
   120 s). The amendment only makes the timeout truthful. Should `--deep-think`
   raise the default, as `--deep-research` does (600 s)? That would widen the
   amendment, so it is not done.
7. **Gemini `--incognito`** (issue filed today) is out of this job's scope and
   untouched. Should it be refused, or implemented?

## Continuation (nixos-ci-bare-002, 2026-11-26)

8. **`--incognito` with `--upload` on ChatGPT.** The temporary-chat FAQ says
   nothing on whether file uploads (or Pro Extended) work in a temporary chat.
   The prototype does not refuse the combination; a live run must check it. If
   uploads are unavailable there, should `ah ask` refuse `--incognito --upload`
   for ChatGPT up front?
9. **Gemini drop then chooser.** When the synthetic drop is not confirmed within
   5 s, the Gemini adapter tries the "Upload & tools" chooser. If the drop was
   merely slow, the page could end up with the files twice; the count check only
   requires each name to appear at least once more than before. Should a second
   copy be a refusal (strict "exactly once")? A live run settles whether it
   happens.
