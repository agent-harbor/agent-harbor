<!-- cspell:disable -->

# Friction notes, batch y4ah8 (agent-harbor)

## 2026-11-29 The status property is indented in the drawer, so an anchored grep counts no provisional records

- Where: Stage A, counting provisional records for the bound (Provisional-Issues.md § "Keep filing behind confirmation"; campaign.md bound step).
- What happened: `grep -l '^:status: provisional' issues/*` printed nothing; the records write `:status:` indented inside `:PROPERTIES:`. The real count was 11.
- Expected: the guide (or `ah issue`) to name a command that counts records by status, so a bound check cannot silently read zero.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: give the count command in Provisional-Issues.md, or an `ah issue list --status provisional --count`.

## 2026-11-29 One checker per claim does not fit a cap of two sub-agents for ten claims

- Where: Stage B; guides/check.md ("You are checking one claim").
- What happened: the template is written for one claim per reader. With two checkers allowed, each got five claims and the per-claim budget ("about thirty tool calls") had to be restated in the brief as about 25 per claim. Both checkers used 43 and 60 tool calls for five claims.
- Expected: check.md to say how to batch claims for one reader (output as an array, budget per claim), or the campaign to allow one reader per claim.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add a batched form of the required output to check.md.

## 2026-11-29 A record that a comparison demonstrates and that the same session then fixes in the spec has no stated shape

- Where: Stage D/E; Provisional-Issues.md § "Confirming" step 4 and § "Findings with no behaviour behind them".
- What happened: F4 and F5 were contradictions between texts plus a code gap. They were filed open by comparison, and then the spec edit removed the contradiction in the next commit. The guide says to rewrite a record against new text when the behaviour is unchanged, but only from the confirmer's side. I rewrote title, kind (contradiction to divergence) and added a dated Evidence note in a third commit.
- Expected: the guide to say that when a spec fix closes the text half of a record, the record is rewritten as the code divergence (or closed when the code already matches), in the same commit as the spec fix or the next.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: one sentence in Provisional-Issues.md § "Findings with no behaviour behind them".

## 2026-11-29 The named spec-writing guide is the `ah spec` command specification

- Where: Stage E instruction "read ah-lib/guides/Spec-Driven-Development.md and the repository's specs/Spec-Writing.md first".
- What happened: specs/Spec-Writing.md is the 2874-line specification of `ah spec` (generation, refinement loop). Its writing rules are only in § "Design-as-planned voice (and why)" and § "The gutting floor". The style rules that decided the edits came from Spec-Driven-Development.md (DRY, no history).
- Expected: the prompt to point at the sections, or a short style guide to exist.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: point the campaign prompt at Spec-Writing.md § "Design-as-planned voice".

## 2026-11-29 Records name spec commits that the HOLD keeps off agents

- Where: Stage C/E with the operator's HOLD on pushes to agents.
- What happened: the F4 and F5 records cite 2dc64359b and 47e6a4a42 as the commits that settled the text. Those SHAs are local; if the landing rebases them, the records cite SHAs that never reach agents.
- Expected: guidance on citing a commit that is not yet landed (cite the commit subject, or update the SHA at landing).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: whoever lands the pending commits checks the two SHAs in the records after a rebase.
