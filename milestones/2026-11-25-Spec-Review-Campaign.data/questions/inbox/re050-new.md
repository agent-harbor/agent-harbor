<!-- cspell:disable -->

# New questions (reconcile re050)

These are decisions that findings in batches d067–d070 are waiting on, and that no entry in `questions/index.tsv` covers yet. I matched each one against the index by the decision it asks, not by its wording. I found no match: the four batches' own `questions-d06x.md` files never reached the index. Each entry names the batch question it comes from. The quotes are from that batch's `report.md`, or from its `checks.json` where marked. Options marked "(report)" are the batch's own. Where the report states only a recommendation, the other option is the status quo it would replace.

## new:1. Does hosted billing alone put a SKU in the 20% tier? (d067 Q1, F00; platform)

**Question.** Program § 3 puts any SKU that relies on hosted billing in the Managed-Infrastructure tier (20%), and a Referred sale always uses Schelling Point's checkout and invoicing. § 7.1 says that Resold and Referred have the same economics, so do Schelling Point's checkout and invoicing alone put a SKU in the 20% tier?

**Options.**

1. No: checkout and invoicing do not count as AH Infrastructure, so § 3 and the contracts drop "hosted billing" from the tier test (recommended by the report).
2. Yes: § 7.1's equivalence claim is withdrawn, because a Referred SKU is always Managed-Infrastructure.

**Report.** "Q1 (F00): do Schelling Point's checkout and invoicing alone put a SKU in the 20 % tier? Recommended: no. The record is open, awaiting this." Record: platform `issues/2026-11-30-a-referred-sku-is-always-managed-infrastructure-because-hosted-billing-sets-the-tier-while-the-sub-models-are-said-to-pay-the-same.md`. Related to Q-993 (which SKUs can be Software-Only), but that question asks a different thing.

## new:2. How does the pricing floor treat a metered capability inside a flat-priced bundle? (d067 Q2, F02; platform)

**Question.** The floor compares the bundle's AH uplift with a published per-unit price, but a metered Capability sold inside a flat bundle has no fixed quantity to compare with. How does the floor apply to it?

**Options.**

1. An included quantity is declared, and overage is charged at no less than the Schedule A rate (recommended by the report).
2. Metered Capabilities may not be put in flat-priced bundles.

**Report.** "Q2 (F02): how does the floor treat a metered Capability inside a flat-priced bundle? Recommended: an included quantity, with overage at no less than the Schedule A rate." Spec commit `ba8dd00` fixed the quantity and period part. Q-992 (the floor is absolute) does not settle the metered case.

## new:3. What does a price change do to existing fixed-term commitments and renewals? (d067 Q3, F03; platform)

**Question.** The contracts fix which Schedule A version prices a metric event, but they never say how a mid-term price change affects an existing customer contract, Resold wholesale invoicing or a renewal. Does the new price reach a committed term?

**Options.**

1. The committed term is price-protected, and the new price applies at renewal (recommended by the report).
2. The new price applies from its effective date, including to existing terms.

**Report.** "Q3 (F03): what does a price change do to existing fixed-term commitments and renewals? Recommended: price protection for the committed term; the new price applies at renewal." checks.json: "Nothing found says how a mid-term price change affects existing customer contracts, Resold wholesale invoicing or renewals." Spec commit `f8d9a61` fixed the version pointer.

## new:4. Which training regime governs a workspace served by SKUs with different regimes? (d067 Q4, F04; platform)

**Question.** The default training regime and the stricter per-SKU regime work at different granularities, and nothing says which governs content in a workspace that serves both. And where does a white-labeled customer opt out?

**Options.**

1. The strictest regime wins, and the opt-out is exposed through the Partner API (recommended by the report).
2. The regime follows the SKU that handled each item of content, and the Partner relays opt-outs.

**Report.** "Q4 (F04): which training regime governs a workspace served by SKUs with different regimes, and where does a white-labeled customer opt out? Recommended: the strictest regime wins, and the opt-out is exposed through the Partner API." Q-307 asks about the training role (F06 of r4ap1), not about this.

## new:5. Which objection timeline governs a new LLM sub-processor, and may content reach it while an objection is pending? (d067 Q5, F06; platform)

**Question.** The program and the PA restate the DPA § 6.5 objection periods differently, and those periods run past the activation date. Which timeline governs, and may a provider that is under objection receive content?

**Options.**

1. The DPA governs, and a new provider stays off for an existing SKU until the Partner enables it (recommended by the report).
2. The program/PA timeline governs, and the provider is active from the notice date subject to later objection.

**Report.** "Q5 (F06): which objection timeline governs a new LLM sub-processor, and may it receive content while an objection is pending? Recommended: the DPA governs, and a new provider is off for an existing SKU until the Partner enables it." Spec commit `3b68e8f` fixed the cross-reference.

## new:6. Should the store bump `user_version` for `prefix_references`? (d068 Q1, F21; reprobuild-pm)

**Question.** `prefix_references` is listed as an additive schema change, yet an older build's collector can reap a prefix that it holds. Should the store bump `user_version`, so that older builds are refused?

**Options (report).**

1. No: keep the change additive for now, state the residual, and fold the bump into the next incompatible change (recommended).
2. Yes: bump now and refuse older builds.

**Report.** "Q1 (F21). Should the store bump `user_version`, refusing older builds, so that their GC cannot reap prefixes held through `prefix_references`? Recommended: no, keep it additive for now, state the residual, and fold the bump into the next incompatible change."

## new:7. Does peer publishing waive the S7 completeness gate for in-place restores? (d068 Q2, F22; reprobuild-pm)

**Question.** The S7 completeness gate applies only to records stored by `--restore-cached-outputs`. An in-place record stored for the peer publisher is restorable even when its action left undeclared products. Should one rule govern every restore?

**Options (report).**

1. One rule for every restore: a record with undeclared products is never restored (recommended).
2. Keep the 2026-11-03 rider: peer-published in-place records skip S7.

**Report.** "Q2 (F22). Does peer publishing waive the S7 completeness gate for in-place restores? Recommended: one rule for every restore, never restoring a record with undeclared products."

## new:8. Is the system shared store public-only, or tenant-confidential? (d068 Q3, F25; reprobuild-pm)

**Question.** Realized prefixes in the system shared store are world-readable (0755/0644), and no rule declares the store public-only or confidential. Which is it?

**Options (report).**

1. Public-only: private realizations go to the per-user store, and queries are scoped to the caller (recommended).
2. Tenant-confidential: the store gets per-tenant ACLs.

**Report.** "Q3 (F25). Is the system shared store public-only, or must it keep each tenant's artifacts confidential? Recommended: public-only, with private realizations in the per-user store and queries scoped to the caller."

## new:9. Is M70 a real-host gate, or a sandboxed gate plus a separate real-host qualification? (d068 Q4, F27; reprobuild-pm)

**Question.** The dotfiles test design says M70 must hit the real Windows host with no mocks, but the passed milestone confined it to a sandbox, as the test-suite guidelines require. Which is the gate?

**Options (report).**

1. A sandboxed gate, plus a separate real-host qualification that the user starts (recommended; matches the passed milestone).
2. A real-host gate, with an exception to the test-suite guideline.

**Report.** "Q4 (F27). Is M70 a real-host gate, or a sandboxed gate plus a separate real-host qualification the user starts? Recommended: the split, which matches the passed milestone."

## new:10. What does a project diff "equal" over a truncated ABI v2 input mean? (d069 Q1, F05; codetracer-pm)

**Question.** Project-Definitions §7.1 and §8 do not say what a custom comparison's "equal" over truncated executable inputs means, and the host reports it as a plain `cvEqual`. What should the host do with it?

**Options.**

1. The host discards it and falls back to the structural diff (recommended by the report).
2. The outcome is reported as indeterminate.
3. The module declares a partial answer.

**Report.** "F05: an 'equal' from a project diff over a truncated ABI v2 input. Recommended: the host discards it and falls back to the structural diff." checks.json: "whether truncated inputs yield an indeterminate outcome, a host-side refusal or a module-declared partial answer is a policy choice for the owner."

## new:11. `chain-snapshot@3`, or keep the in-place `@1`/`@2` exception? (d069 Q2, F08; codetracer-pm)

**Question.** Snapshot contract §5.2a records an acknowledged in-place exception for six facts under `@1`/`@2`, and leaves open a bump to `@3`. Should the contract bump, or keep the exception?

**Options.**

1. `chain-snapshot@3` at the next full producer re-run (recommended by the report).
2. Keep the in-place exception.

**Report.** "F08: `chain-snapshot@3` for the six facts, or keep the in-place exception. Recommended: `@3` at the next full producer re-run." Below the bar: "the document already records it as an open decision".

## new:12. What path layout separates the search index format from its rebuild generation? (d069 Q3, F10; codetracer-pm)

**Question.** The `{version}` segment of `/idx/hash/{version}/` names both the wire format and the rebuild, and the name shards carry no version at all, all under one-year immutable caching. What layout should replace it?

**Options.**

1. `/idx/hash/{format}/{gen}/` plus a short-lived `current.json`, and the same for names (recommended by the report).
2. Keep one segment, and drop `immutable` from rebuilt paths.

**Report.** "F10: index path layout. Recommended: `/idx/hash/{format}/{gen}/` plus a short-lived `current.json`, and the same for names." Record: codetracer-pm `issues/2026-11-30-the-search-index-version-segment-names-the-wire-format-so-a-rebuild-rewrites-year-cached-immutable-urls.md`.

## new:13. On indexable transaction pages, does warming yield to the SEO rule? (d069 Q4, F12; codetracer-pm)

**Question.** Rendering-And-Delivery §3.3 has indexable transaction pages prefetch the replay wasm and trace bytes, while SEO §10.3 forbids heavy execution except on the debug route. Which document governs?

**Options.**

1. SEO governs: on indexable pages, warming starts at the first interaction (recommended by the report).
2. Warming governs, and SEO §10.3 gains an exception.

**Report.** "F12: on indexable pages, warming starts at the first interaction (SEO governs)." Record: codetracer-pm `issues/2026-11-30-an-indexable-transaction-page-is-told-to-prefetch-the-replay-wasm-and-trace-bytes-and-forbidden-to-load-them.md`. The sitemap half was fixed in `045cc8fc`.

## new:14. Must block suggestions check published coverage, and is name search exact-token or prefix? (d069 Q5, F11; codetracer-pm)

**Question.** Numeric suggestions treat every block below head as published, and whole-term shard hashing cannot serve the prefix autocomplete that Page-Descriptions §9 promises. Which behaviour does the spec choose for each?

**Options.**

1. Block suggestions check published coverage, and name search is exact-token (recommended by the report).
2. Block suggestions check published coverage, and name search gets prefix postings.
3. Numeric suggestions are labelled unverified.

**Report.** "F11: block suggestions check published coverage. Name search is exact-token, or gets prefix postings."

## new:15. Should the anonymous job `GET` return state only? (d069 Q6, F13; codetracer-pm)

**Question.** An anonymous `GET` on a derivable jobId returns `acceptedAt`, which BT-25 does not cover. Should it return state only, with `acceptedAt` going to the requester in the `POST` response?

**Options.**

1. State only on the anonymous `GET`, with `acceptedAt` in the `POST` response (recommended by the report).
2. Accept and disclose coarse status.
3. Give admitted requesters an opaque polling capability.

**Report.** "F13: the anonymous job `GET` returns state only. `acceptedAt` goes to the requester in the `POST` response."

## new:16. What does `trace events --range S:E` count, and how are threads merged? (d069 Q7, F24; codetracer-pm)

**Question.** events.md never says whether the sequence number that `--range` selects is a GEID, a per-thread ordinal or an output position. It also never says how unsynchronized threads are merged. Which rule holds?

**Options.**

1. `--range` is over GEIDs, and threads are merged by synchronization, then GEID (recommended by the report).
2. `--range` is over output position; the implementation's current behaviour is documented as-is.

**Report.** "F24: `--range` is over GEIDs, and threads are merged by synchronization, then GEID." checks.json notes that the implementation concatenates whole thread streams and applies `--range` to the position in that concatenation.

## new:17. Does `trace info`'s `supportedReplayModes` stay posture-only, or become host- and engine-aware? (d069 F21; codetracer-pm)

**Question.** On Windows, `supportedReplayModes` lists `strong-kernel`, which every Windows engine refuses, against the page's Responsibility that a user can tell before trying why a replay would fail. Should the line be renamed as posture-only, or made host-aware?

**Options (report).**

1. Rename the line (`postureReplayModes`).
2. Add a host- and engine-aware line once ct/replay.md's open question (engine refusal vs `ct` reading `trace info`) is decided.

**Report.** "F21: `trace info`'s Responsibility says that a user can tell why a replay would fail before attempting it, but `supportedReplayModes` is posture-only. Either rename the line (`postureReplayModes`), or add a host- and engine-aware line once ct/replay.md's open question ... is decided." Below the bar. The batch asked no question for it.

## new:18. Should `ct record --backend rr|mcr|ttd` be refused for a target with a dedicated recorder? (d070 Q1, #3; codetracer-pm)

**Question.** `ct record --backend rr example.py` silently ignores the value, which the spec records as a gap left open pending what `db` means. Should an explicit native backend be refused for a dedicated-recorder target?

**Options.**

1. Refuse rr/mcr/ttd, and keep `db`/`materialized` as the desktop sentinel (the report's framing).
2. Accept the value with a `note:` on stderr.

**Report.** "Q1 (#3): should `ct record --backend rr|mcr|ttd` be refused for a target with a dedicated recorder, with `db`/`materialized` kept as the sentinel?"

## new:19. Which file declares build tasks? (d070 Q2, #9; codetracer-pm)

**Question.** Edit-Mode-Toolbar EMT-D3 declares `.codetracer/build.yaml` superseded, while EMT-D34 and Build-Output-Pane §3.14 (and the code) use it. Which source declares build tasks?

**Options (report).**

1. `.codetracer/build.yaml` only.
2. `tasks.json`/`package.json`.
3. Both, ranked.

**Report.** "Q2 (#9): which file declares build tasks: `.codetracer/build.yaml`, `tasks.json`/`package.json`, or both ranked?"

## new:20. Which language is `primary` for a native binary that links two languages? (d070 Q3, #14; codetracer-pm)

**Question.** Under C1, a `certain` claim wins `primary`, so a C program that statically links Go comes out as primary=go even when C has far more DWARF sources. Which rule picks `primary`?

**Options (report).**

1. The entry point's (or main CU's) language.
2. DWARF weight.
3. C1 as today.

**Report.** "Q3 (#14): which language is `primary` for a native binary that links two languages: the entry point's, the DWARF weight's, or C1 as today?" Spec commit `4a912b1d2` fixed the `certain` level.

## new:21. How does a reader tell a qualified interning payload from a bare name? (d070 Q4, #10; codetracer-pm)

**Question.** The spec says that 0x1f never occurs in a path, but POSIX allows it, and the Nim reader splits every `paths.dat` record at it. How should the format tell qualified payloads apart?

**Options (report).**

1. The container declares it (format version or meta flag).
2. Names are escaped or length-prefixed.
3. The byte is refused at write.

**Report.** "Q4 (#10): how a reader tells a qualified interning payload from a bare name. The container declares it, names are escaped, or the byte is refused." Record: codetracer-pm `issues/2026-11-30-an-unqualified-path-that-contains-byte-0x1f-is-read-back-as-a-qualifier-and-a-shorter-name.md`.

## new:22. Where do a Noir Studio snapshot's immutable bytes live, given that `/s/<id>` is also the page? (d070 Q5, #19; codetracer-pm)

**Question.** `/s/<id>` is both the SPA address and the immutable bundle object, so the application shell gets a one-year `immutable` header. Where should the bundle bytes live?

**Options.**

1. A path distinct from the `/s/<id>` page address, with `immutable` on that path only (checks.json ideal design).
2. Keep one address, and drop `immutable` from it.

**Report.** "Q5 (#19): where a snapshot's immutable bytes live, given that `/s/<id>` is also the page." Ledger: "#19 residual, open (awaiting decision) once Q5 is answered".
