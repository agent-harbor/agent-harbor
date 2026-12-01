<!-- cspell:disable -->

# Filing report: batch r7rb (reprobuild-specs, cluster cov-reprobuild-specs-spec-s6)

> **Manager-only document. It names private paths and a private tracker. Do not paste it into any public tracker, commit message or document.**

STAGE A DONE · STAGE B DONE · STAGE C DONE (no new record; 7 duplicates got evidence) · STAGE D DONE (nothing to move) · STAGE E DONE (1 spec commit) · STAGE F DONE

## Placement (Stage A)

- Every finding is about `spec/ReproOS-Add-On-Mode.md` (and its threat model) in `reprobuild-specs` = **reprobuild-pm** (private; `gh repo view`: PRIVATE, ADMIN). Records go in `reprobuild-pm/issues/` as Markdown with a header table, as in `precedent/filing-report-reprobuild.md`. Mainline `latest`, direct fast-forward push, no managed hooks in the fresh clone.
- reprobuild (public) was read only. Nothing was written to it.
- Clones: `--filter=blob:none`, full history (`is-shallow-repository` false), under `work/`: `pm` (mine), `c1-pm`/`c1-rb`, `c2-pm`/`c2-rb` (one set per checker). Read at reprobuild-pm `latest` `17ec5a73d` (bundle commit `f263a7e8`; the two later spec commits do not touch the cited passages) and reprobuild `agents` `6b13f65f54`.
- Duplicate search: grep of live `issues/` for each finding's terms; the deleted-path list (`git log --diff-filter=D --name-only -- issues/`, 1883 paths); the add-on milestones file.
- Bound: the tracker already held **17** provisional records whose Area names the add-on spec. No new unconfirmed record could be filed. None was needed.

## Counts

|                                                    | n                                                   |
| -------------------------------------------------- | --------------------------------------------------- |
| Checked                                            | 10                                                  |
| Holds                                              | 0                                                   |
| Holds in part                                      | 2 (F02, F04)                                        |
| Already specified: reviewer miss                   | 6 (F01, F03, F06, F08, F09, F10)                    |
| Already specified: spec lags code                  | 0 as a verdict. F02's side part is one: see Stage E |
| Does not hold                                      | 2 (F05, F07)                                        |
| Duplicates (evidence added to the existing record) | 7 (F01, F02, F03, F04, F06, F08, F09)               |
| Filed as provisional                               | 0                                                   |
| Moved to open                                      | 0                                                   |
| Specs changed                                      | 1 commit                                            |
| Plans filed                                        | 0                                                   |
| Waiting in the ledger                              | 0 (`ledger-waiting.json` is `[]`)                   |

Precision: held, counting holds in part, over checked = 2/10 = **0.20**. Claims accurate as statements about the text = 8/10, but all 8 restate a gap that the spec itself declares. New defects not already on file = **0/10**.

## Verdicts (`checks.json` has quotes, defeaters and corrections; `checks-raw/` has each checker's answer)

- **F01** (CRITICAL, rollout gate does not enforce D3/D5/D8): already specified: reviewer miss. §12.4 "Deviations that bind a stage" states each point and names an owner-decision issue for each. Shared condition 5 already requires a named human to accept the host's deviations. D8 is not an _accepted_ deviation. Duplicate of `2026-11-12-d3-admission-condition-is-missing-from-the-owner-approved-rollout-gate.md`.
- **F02** (HIGH, agent binary upgrade has no trust transition or rollback): holds in part, Medium. Holds: §10.5 says the engine is "checked against nothing", and decision 164 never points the units back. Does not hold: "decided but unimplemented". The re-point landed at reprobuild `ec92b5b8d3` (on `agents`). Duplicate of `2026-11-12-how-the-root-agent-own-binary-gets-updated-...md` (owner decision pending). Side part: §10.5 contradicted §6.2 step 4. Fixed (Stage E).
- **F03** (HIGH, firewall table erased by `nftables.service`): already specified: reviewer miss. The §4.1 note states both probed limits and names the issue. §4.4 says the class is not implemented. The code refuses `linux.firewallRule` in operator applies too (`addon_apply.unmanagedKindReason`), so the trigger cannot happen. Duplicate of `2026-11-12-the-firewall-class-ignores-how-distributions-manage-nftables.md`.
- **F04** (HIGH, ucf through a link-form path): holds in part, Medium. The mechanism is already confirmed by a ucf probe in the existing record. The failure comes at the first postinst that runs ucf (normally the install), not at an upgrade. Duplicate of `2026-11-18-ucf-through-a-link-form-path-fails-on-the-read-only-store.md` (confirmed, owner decision).
- **F05** (HIGH, network guard proves SSH, not reachability of the new address): does not hold. §4.5 and threat model T54 define the guard as protecting the management path. Nothing presents a disarm as proof that the new address works. The AR5 gate tests the new address ("After apply the address answers SSH from the test network").
- **F06** (HIGH, hibernation writes secret plaintext): already specified: reviewer miss. §10.3 "Residual: hibernation" states it and names the issue, which lists the same remedies. Medium, since no host in use is shown to hibernate. Duplicate of `2026-11-16-addon-secrets-have-no-control-against-hibernation-...md`.
- **F07** (HIGH, decision 193 leaves state-conversion activation unverified): does not hold. The accepted residual is the missing falsifier cell for the planner reading profile drop-ins on host triggers (the essential-trigger refusal). It is not about restore-before-start, which has its own VM falsifiers (`restore-unordered`, `restore-not-required-by-units`, …). The product step is measured green.
- **F08** (HIGH, release does not ship the sandbox launcher): already specified: reviewer miss. §4.4 says "The release workflow and bootstrap do not ship it yet" and names the issue. The apply refuses with a typed error before writing anything. Duplicate of `2026-10-31-addon-static-artefact-ships-no-sandbox-launcher-for-addon-tools.md` (still open at `agents` `6b13f65f54`, measured by search and added to the record).
- **F09** (MEDIUM, Debian btrfs `/repro` untested): already specified: reviewer miss. §5.1 "_Untested: Debian on a btrfs root_" and threat model G51 state it. The AR4 code is not on `agents`. Duplicate of finding 7 of `2026-11-19-ar4-root-snapshot-minor-findings-to-resolve-at-landing.md`.
- **F10** (MEDIUM, live-mirror locks stop being obtainable): already specified: reviewer miss. It holds as written but is below the bar. §8.3 item 1 "A live mirror's lock has a shelf life" states the limit, the recovery (re-resolve the lock) and that mirroring is not implemented. The realiser fails closed (`ensureVerifiedDeb`). Not filed. There is no pm record. The spec says the rpi2 bring-up plan (infra) carries the operational note. I did not verify that note (the infra repository was not in scope).

I re-checked the key quote or measurement of F02, F08 and F03 myself (the §10.5/§6.2 contradiction, the release-pipeline search, `unmanagedKindReason`, the launcher refusal text, the `hibernat` grep).

## Commits (reprobuild-pm `latest`, pushed; `git ls-remote`/`origin/latest` = `bfcdaf67f`)

| Commit      | What                                                                                                                                              |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `412169a2f` | `spec(addon): §10.5 no longer calls the agent re-point unimplemented`: `spec/ReproOS-Add-On-Mode.md` only, one sentence removed                   |
| `bfcdaf67f` | `issues: re-found add-on findings, one dated entry in each record`: a "Re-found 2026-11-29" section in the 7 duplicate records. No status changes |

Checks: `markdownlint-cli2 --no-globs` on the 7 records gave 0 errors. `typos --config typos.toml` on the added lines exited 0. The repository gate for this passage, `tools/check_addon_agent_update_path_is_stated.py`, prints "add-on agent update path: OK (one path, stated in §6.2 and §10.5)", exit 0, after the edit. No hook ran and none was bypassed (docs-only repository, no managed hooks).

## Stage D

Nothing was filed new, so nothing moved to `open`. The one claim settled by comparison, §10.5 against §6.2 step 4, was demonstrated by:

```text
$ grep -n "decided, not implemented" spec/ReproOS-Add-On-Mode.md
11227:    rule are decided, not implemented (§6.2 step 4).
$ grep -n "Implemented 2026-11-16 (A9 review round 17)" spec/ReproOS-Add-On-Mode.md
2456:     - *Implemented 2026-11-16 (A9 review round 17), landed at reprobuild
$ git merge-base --is-ancestor ec92b5b8d3 origin/agents && echo ec92-on-agents   # in reprobuild
ec92-on-agents
```

It went straight to the spec fix and into the existing record's evidence, rather than into a new record.

## Stage E: spec change and its gap record

- `412169a2f`, §10.5 "Agent updates". The removed sentence: "The agent units' re-point and the static-image rule are decided, not implemented (§6.2 step 4)."
  - Kind: spec lags code, and duplication: §10.5 restated §6.2 step 4's mechanism and its status, and drifted from it.
  - **Gap record: none needed.** The code already matches. reprobuild `agents` `6b13f65f54` has `own_profile.repointEngine`, `own_profile.RepointedUnits`, `addon_apply.repointEngineChoice` and `store_root.isStaticElf`, plus the preflight check `addon-binary-static`, all from `ec92b5b8d3`.
  - Not yet on `origin/dev`: `ec92b5b8d3` is not an ancestor of `dev`. It reaches users with the next promotion.
  - The open trust-basis question stays with `issues/2026-11-12-how-the-root-agent-own-binary-gets-updated-...md` § "Needs owner decision".
- No other spec edit. Proposed amendments, not made:
  1. **F05**, §13 decision 182 and §4.5 step 3. Reword "proves nothing about the host's reachability on the new network" to "about the host's management path after the switch". It is a wording nuance below the bar, and the gap record is none: the code is not affected.
  2. **Add-on spec hygiene** (friction note 2). The spec carries many "not implemented" / "Untested:" / "It read: …" paragraphs, which describe the current state and history, not the design. Each one already names its issue. Moving them out is a large editorial sweep that needs an operator decision.

## What only a live run or an operator decision can settle

- Owner decisions already pending in the duplicate records:
  - the agent binary's trust basis (F02);
  - the firewall class's lifecycle, options A–D (F03);
  - the ucf remedy (F04);
  - the hibernation control (F06);
  - D5 as a stage condition (F01);
  - a Debian btrfs gate base, or accepting that gap (F09).
- F06: whether rpi2's or arch's kernel offers hibernation (`/sys/power/state` on the host).
- F10: whether to schedule binary-cache mirroring of locked `.deb`s. It is only described in the spec today.
- Whether the add-on spec's residual paragraphs should be swept into issue and milestone records (friction note 2).

## Cleanup

- All ten checker agents have finished. No process of mine is still running.
- Clones are left in `work/` (`pm`, `c1-pm`, `c1-rb`, `c2-pm`, `c2-rb`). They use `--reference-if-able` alternates to `~/m/reprobuild-pm` and `~/m/reprobuild`, which were not otherwise touched.
- Nothing was written to reprobuild.
