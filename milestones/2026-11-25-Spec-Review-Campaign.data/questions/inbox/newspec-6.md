<!-- cspell:ignore Decentralised Veilid cjdns decentralised mixnet newspec organising -->

Priority: high (new specification)

# newspec-6. Who chooses the decentralised group VPN technology, and by when?

**Question.** ROAM-AREQ7 (operator, 2026-12-01) lets a ReproOS group choose a fully decentralised
VPN with metadata protection instead of the brokered Metacraft VPN, "the concrete technologies
for this will be specified later". Should a research milestone in metacraft-pm now evaluate
candidates and bring a recommendation back, or does this wait for you?

**Blocks.** reprobuild-pm `spec/ReproOS-Roaming-Profiles.md` § "Group connectivity modes" and
`milestones/ReproOS-Roaming-Profiles.milestones.org` RR6 (external prerequisite); metacraft-pm
issue `issues/2026-12-01-the-shared-vpn-specs-have-no-decentralised-metadata-protecting-group-mode.md`.
Nothing else is blocked: the brokered mode proceeds.

**Options.**

1. **Research milestone now (recommended).** metacraft-pm's shared VPN plan gains a milestone
   that compares candidates against ROAM-AREQ7's observation (no Metacraft service holds
   membership or relays discovery; a capture of Metacraft infrastructure holds no member list
   or traffic pattern): for example a mixnet transport (Nym-class), onion-routed rendezvous
   (Tor onion services), a self-organising overlay (Yggdrasil/cjdns-class, which hides little
   metadata), or a peer-to-peer framework with private routing (Veilid-class); and it measures
   latency/bandwidth cost. It returns one recommendation for your decision. Consequence: the
   choice is ready when the brokered VPN ships; no technology is committed until you decide.
2. **Wait.** The requirement stays unplanned until you name the technology. Consequence: RR6
   and the metacraft-pm issue stay open with no work against them.

**Drafted wording for option 1** (metacraft-pm `milestones/Shared-VPN-Service.milestones.org`,
new milestone): "Decentralised group transport study: evaluate candidates against ROAM-AREQ7's
observation and VPN-A6/A7, measure latency and bandwidth cost on the reference desk, and record
one recommendation for the operator. No implementation."
