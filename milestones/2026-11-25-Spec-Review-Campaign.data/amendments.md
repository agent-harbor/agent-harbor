<!-- cspell:disable -->

# Spec amendments made during the campaign

Every change to a specification made by an agent in this campaign, with its
file, section, new text, reason and approval state. **An agent cannot approve a
spec.** "Approved" would have to name a person; none is named here, so every
entry is unapproved until the operator says otherwise.

## A1: `specs/CLI/ai-workflow.md` § `ah bundle`: repository resolution, refusal, all-or-nothing

- **State:** LANDED on `agent-harbor` `agents` as `6360cae6f3` by a fix session
  (`docs(spec): state how ah bundle resolves, refuses and writes`), through the
  landing queue. **Not approved by a named human.** It was instructed as a
  "documents what the specs already require" change and reported as such.
- **What it says:** patterns are relative to the repository of Configuration.md
  § "Repository discovery" (`--repo` when given, otherwise the nearest
  version-control root, never the working directory); a `--repo` that does not
  exist is reported as "repository not found"; a bundle whose `include` or
  `primer` pattern matches no file is refused, naming every such pattern per
  bundle, writing nothing; a glob NAME is all-or-nothing; `ah ask --attach-bundle`
  and `ah research --attach-bundle` pack exactly as `ah bundle --stdout`; the
  default `--out-dir` is `<repo>/.ah/bundles/`.
- **Why:** the two `ah bundle` defects found in M2 were fixed; the spec was
  silent on the behaviour the fixes implement. Sources already in force:
  Configuration.md § "Repository discovery" and Spec-Writing.md ("a bundle whose
  `include` or `primer` pattern matches no file is refused").
- **What goes beyond the sources:** the all-or-nothing rule for a glob NAME and
  the default output directory are choices of the fix, not statements of the
  older specs. These two need your decision.
- **If you disagree:** revert `6360cae6f3` and the behaviour it documents in
  `bundle.rs` together; the code is covered by tests.

## A2 (proposed, NOT landed): `specs/CLI/ai-workflow.md` § "Planned Changes: Real File Attachments and Truthful Timeouts for `ah ask`"

- **State:** `Proposed`, on branch `feat/ask-real-attachments` only. The branch
  is deliberately unregistered with the landing queue so it cannot land.
- **Questions for the operator:** D10, D14 (`experiment/attachments-questions.md`).
