# Apply Specification-Refinement Findings

You are editing existing specification files in this repository. Apply every accepted
finding in `{{FINDINGS_PATH}}` to the documents it names.

This is an **EDIT** task, not a rewrite task. Use your file-editing tools to make surgical,
in-place changes.

## Absolute rules

- Preserve ALL unrelated content exactly as-is. Do NOT rewrite, reflow, or re-emit a whole
  document. Touch only the sections the findings name.
- Do NOT delete sections, headings, or requirements the findings do not ask you to change.
  Each file must retain essentially all of its original length and structure.
- Write in **design-as-planned voice**: state what the system IS and DOES, as if it had
  always been the plan. Never use history or changelog wording — no "previously", "now",
  "changed from", "fixed", "updated", "removed", "addresses issue".
- Make the minimal edits that satisfy each finding, then stop. Do not add unrelated
  requirements or opportunistically improve neighbouring prose.
- Skip every entry marked `ALREADY_PRESENT`.
- Do NOT commit. Leave the edits in the working tree; the campaign delivers them.

> Whole-document regeneration is forbidden for a reason: a model asked to re-emit a
> 2500-line specification has been observed returning a two-line summary that destroyed the
> file. Editing in place makes that failure mode impossible.

{{GUIDANCE}}
