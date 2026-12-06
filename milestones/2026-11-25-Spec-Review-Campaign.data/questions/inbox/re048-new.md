<!-- cspell:ignore deepreview omnibox -->

# New questions (from confirm-re048 reconciliation)

These d061 findings hold and wait on an owner decision. d061 asked each one in its `questions-d061.md`, but none
is in `questions/index.tsv` and no existing Q asks the same decision. Every entry is for codetracer-pm
(`design/agent-harbor-front-end/` and `Marketing/`). The quotes come from `reports/d061/checks.json`
(checker `ideal_design` and `reason`) and `reports/d061/report.md`.

## new:1 Receipt for a multi-agent or scheduled launch (d061 #0, d061 Q1)

**Question.** The composer can launch several agents at once, or accept a scheduled launch, but `brief.md` and p2c D9
give a single "Started … session …" receipt. Should the receipt be one notice per session the launch creates, and
what does an accepted scheduled launch show?

**Options.**

1. One notice per created session, built from the ids in the answer (INV-P2-10, D9). A scheduled launch gets its own
   acceptance receipt, and managing the schedule stays with Agent Harbor (INV-X-05).
2. Keep the single receipt and make admission explicitly atomic. Say what a scheduled acceptance reads.

**Report quoted.** "One notice per session the launch creates (INV-P2-10), built from the ids in the answer (D9).
Schedule management stays with AH (INV-X-05). Receipt for an accepted scheduled launch needs an owner decision."
Checker: "nim-agents Receipt.notice is one string and launchLine reads the first delivery."

## new:2 How a folded launch form is edited on terminal and GPUI (d061 #1, d061 Q2)

**Question.** On hosts that cannot scroll (terminal, GPUI panel size), `brief.md` and study D75/D84 fold the launch
form into a summary, and nothing says how to unfold or edit it. Does pressing the summary open the full form, and
does the draft carry over?

**Options.**

1. Unfold in place.
2. Open an overlay.
3. Open the omnibox composer's scrolling sheet, carrying the draft over.

**Report quoted.** "needs owner decision: on a folded host, does the summary open the full form (in place, overlay,
or the omnibox composer's scrolling sheet), and does the draft carry over?" Checker: "in ah_tui_control_center.nim
the summary takes no press."

## new:3 "Nothing waiting" claims while a fleet server is unreadable (d061 #5, d061 Q3)

**Question.** Agent Harbor's Inbox-Prioritization spec says a client must report the inbox as incomplete, but the
chrome title `No input required`, `inbox empty`, the empty-inbox view and the control center's `No session waits for
you.` have no partial-knowledge variant. Should every such statement say it only after a complete read, and should
the control center keep its inbox-derived waiting list when only the initiatives read fails?

**Options.**

1. Every "empty" statement names the unread server when the read is incomplete. The control center shows the
   waiting list independently of the initiatives read.
2. The statements become incomplete-aware, but the control center keeps hiding the waiting list (brief, P2c K5).

**Report quoted.** "Whether the control center keeps its waiting list when the initiatives fail is not settled by the
documents: needs owner decision: show the inbox-derived waiting list independently of the initiatives read, or keep
hiding it as brief/P2c K5 specify."

## new:4 Which source decides an initiative's sessions (d061 #6, d061 Q4)

**Question.** `captures/CTF-P1c/review-5b/findings.md` and `initiatives_vm.nim` make a row's membership the union of
`Initiative.sessionIds` and `FleetSession.planId`, so a session can be counted in two initiatives. Which source is
authoritative, and how are conflicts and removals resolved?

**Options.**

1. `Initiative.sessionIds`, which the server computes per campaign, is authoritative, with `planId` as a fallback.
2. `planId` is authoritative, with `sessionIds` as a fallback.

**Report quoted.** "needs owner decision: whether Initiative.sessionIds (server-computed per campaign) or
FleetSession.planId is the authoritative membership, with the other used only as a fallback, and how conflicts,
removals and cross-initiative duplicates are resolved."

## new:5 Does the P3 layout gate judge the `panel` size (d061 #9, d061 Q5)

**Question.** The CTF-P3 layout report judges Changes and Inbox only at laptop and sidebar, while the brief requires
`panel`. Study §11.8 excluded `panel` because "P2b Q14 has not landed panel", and that reason no longer holds. Does
`panel` join the geometry gate for Changes and Inbox, or is the cover tests' state comparison at `panel` enough?

**Options.**

1. Add Changes and Inbox to `sizesOf`/`PanelFamilies`, giving 372 and 54 frames.
2. Keep the exclusion, and restate §11.8's reason.

**Report quoted.** "§11.8 chose otherwise on a premise that is now stale, so this is ultimately needs owner
decision: whether the cover tests' state comparison at panel is enough, or whether panel joins the geometry gate
for Changes/Inbox."

## new:6 A visible expand cue on the ACI-AREQ5 sidebar line (d061 #12, d061 Q6)

**Question.** In p1d D12–D15, a press on the pie expands an initiative that has no chip, but nothing shows the
operator that the line can be expanded. ACI-AREQ5 limits the line to pie, name and chip. May that line gain a
disclosure or expanded-state cue?

**Options.**

1. Add a visible disclosure or expanded-state cue (this changes ACI-AREQ5).
2. Keep the line as it is. The pie press, `aria-expanded` and the tree keys are enough for the prototype.

**Report quoted.** "This is a stated requirement, so only the developer can answer." Checker: "needs owner decision:
whether the ACI-AREQ5 line (just pie, name and chip) may gain a visible disclosure cue or expanded-state cue for
initiatives without a chip". The checker judged it below the issue bar.

## new:7 How long a typed sudo password may live (d061 #18, d061 Q7)

**Question.** `p3-changes-and-inbox-study.md` clears the sudo password only "once a receipt arrives", and its scripted
`never` receipt leaves the password held. Is it cleared at submit, or on cancel, navigation, source reset and page
disposal? Is "the form" distinct from `InboxItemVM`?

**Options.**

1. Clear at submit time.
2. Clear on receipt, and also on cancel, navigation away, source reset and page dispose. Define the form's state as
   separate from `InboxItemVM`.

**Report quoted.** "Needs owner decision: whether the password is cleared at submit time (or on page dispose,
navigation and source reset) instead of at receipt, and whether 'the form' is distinct from InboxItemVM." The
checker judged it below the issue bar.

## new:8 Is DeepReview an offering (d061 #26, d061 Q8)

**Question.** `Marketing/Home-Copy.md` sells DeepReview as available now. `Offering-Map.md` (C1–C7), `Website-IA.md` and
`Rollout-Roadmap.md` name no DeepReview offering. Does it become a priced offering, or is the home bullet relabelled
as future functionality?

**Options.**

1. Add DeepReview as an offering (C8), with its page, pricing, gates and rollout phase.
2. Relabel the home-page bullet as roadmap and remove the shipping-level promises.

**Report quoted.** "needs owner decision: add DeepReview as a priced offering with page and gates, or relabel the
home bullet as future functionality." Record: codetracer-pm
`issues/2026-11-30-the-home-page-sells-deepreview-while-the-offering-map-site-map-and-rollout-name-no-deepreview-offering.md`
(`de240172`, open, awaiting decision).

## new:9 What the TPS plan's overheat flash looks like (d061 #27, d061 Q9)

**Question.** `The-Flame-TPS-Plan.md` §5.2 keeps `color_ramp` unchanged, and the shipped `ColorRamp::sample` clamps to a
four-key deep-red→white ramp. The "magenta-blue overheat key" that §5.3 relies on therefore cannot render. Is the
ramp extended with an overheat key and an unclamped heat input, or is the flash redescribed as what the clamped ramp
produces?

**Options.**

1. Extend `ColorRamp`/`FireParams` with an explicit overheat key and an unclamped (or separately clamped) heat input.
   This changes the Scene 1 edit-surface text.
2. Redescribe the Bug A′ flash as what the unchanged clamped ramp actually produces.

**Report quoted.** "needs owner decision: either extend ColorRamp/FireParams with an explicit overheat key and an
unclamped (or separately clamped) heat input ... or redescribe the Bug A' flash as what the unchanged clamped ramp
actually produces". Record: codetracer-pm
`issues/2026-11-30-the-tps-plans-overheat-flash-needs-a-ramp-key-the-unchanged-clamped-colour-ramp-does-not-have.md`
(`c14b4412`, open, awaiting decision).
