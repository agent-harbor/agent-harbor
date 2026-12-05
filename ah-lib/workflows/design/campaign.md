{{PLAYBOOK}}

## Developer Brief

{{BRIEF}}

## Campaign Conventions

- Serve previews from `{{CONTENT_DIR}}/`, one directory per concept.
- Each concept directory must contain: {{REQUIRED_ARTIFACTS}}.
- The developer previews `{{PREVIEW_ENTRY}}` inside each concept directory. That is the path
  to attach to each feedback option, so the WebUI serves the real rendered prototype rather
  than a description of it.
- {{AGENTS}}

You own the state of this campaign. The rigid loop that would otherwise run this is
stateless and prone to declaring a design finished because it ran out of rounds; you are
here because judging when a design is actually done requires looking at it.

Each concept gets at most {{MAX_ROUNDS}} review rounds (`--max-rounds`). A concept that reaches it is
presented as it stands, with the reviewer's open notes.

{{SKILL}}
