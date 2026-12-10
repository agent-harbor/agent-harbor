# Cross-repo consistency review: Reprobuild ↔ Agent Harbor (review-xc-rb-ah), 2026-12-10

<!-- cspell:ignore ahsbx decbfc unpushed repro -->

Session `review-xc-rb-ah`. Read at:

- agent-harbor `agents` = `85225edc199bd793ca6ec6db4e1463d5612666dd` (cited `@85225edc`);
- reprobuild-pm `latest` = `56b9e70eba159f23d7759e84dc2a228448e80680` (cited `@56b9e70e`);
- for feasibility only, code read with `git grep`/`git show`: reprobuild `agents` `2075be954a78`, io-mon `agents`
  `8decbfc5`, nim-stackable-hooks `agents` `af4cc49a`.

Method: two finder passes over the shared-interface sections of each pair, then an independent reader re-read
every cited text at the tips (the check before filing; no finding has been confirmed by a test). Nothing was
built or run. Every filed issue is `provisional`, and each was de-duplicated against `issues/` in both
repositories and audit-mgr's claim ledger (area `review-xc-rb-ah`). The cap was 6 issues; the rest are deferred below, ranked. This ledger has a twin in
reprobuild-pm `Measurements/2026-12-10-consistency-review-xc-rb-ah.md`.

## Document pairs checked

| Reprobuild side (reprobuild-pm `spec/`)                                                                                                         | Agent Harbor side (`specs/`)                                                                                                                                                          | Result                            |
| ----------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------- |
| Agents-Landing-Queue.md (§0–§2, §3.2–§3.6, §4, §5.1–§5.4, §6.1–§6.2, §7, §9, §10 T6, §11, §13.2–§13.3)                                          | Agents-Branch-Gates.md (AGG-AREQ1–3), with AGENTS.md § "Landing on `agents`" and the landing hooks for feasibility                                                                    | B4 (deferred)                     |
| Monitor-Hook-Shim.md (foreign preloads; § "Agent Harbor's shim and the blessed daemon connection"; § "Linux nested shims")                      | Command-Execution-Tracing.md (§ Runtime Modes, § Several copies of the shim, § Build-tool monitors beside the shim, § 2, § 7, § 8), followed into Stackable-Hooks-Coordination-ABI.md | A1, A2 filed; A3, A5, A6 deferred |
| Sandbox-And-Monitoring.md (§ Primary Design Choice, § Existing Hooking Library Reference, § The Network Dimension, § Remote Workers)            | Command-Execution-Tracing.md, the ABI, Sandboxing/Local-Sandboxing-on-Linux.md § 5.4                                                                                                  | A5 (deferred)                     |
| ReproOS-Agent-Integration-Protocol.md (whole)                                                                                                   | ReproOS-Integration.md (whole), Negotiated-Access-Standard (levels, NS2)                                                                                                              | A4 (deferred)                     |
| Sovereign-CI-Fleet.md (whole)                                                                                                                   | Repository-State-Fetcher.md, Workspace-Repositories.md, Remote-Test-Execution.md                                                                                                      | no mismatch                       |
| Distributed-Execution.md, Distributed-Execution-Threat-Model.md, Test-Certificates.md, CLI/test.md, CLI/certify.md                              | Remote-Test-Execution.md (whole)                                                                                                                                                      | B1, B2 filed; B5 deferred         |
| Shared-Clone-Pool-Integrity.md, Workspace-And-Develop-Mode.md, CLI/workspace.md, Workspace-Manifests.md, Retired-Names.md, Tool-Owned-Caches.md | Repository-State-Fetcher.md (§ Reprobuild clone-cache mode), Workspace-Repositories.md                                                                                                | B3 filed; B6, B7 deferred         |

## Filed (5 findings, 6 records)

| #   | Severity / kind                 | Finding                                                                                                                                                                                                                                                                                                             | Issue(s)                                                                                                                                                                                                                                                                                                                         |
| --- | ------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| B1  | medium, contradiction, security | RTX prefers Reprobuild for macOS and Windows test runs. Reprobuild's default `trusted` macOS/Windows leases do not meet RTX backend obligation 1, and RTX's capabilities and selection carry no isolation level. Both sides change.                                                                                 | agent-harbor `issues/2026-12-10-remote-test-execution-prefers-reprobuild-for-macos-and-windows-whose-default-workers-do-not-meet-backend-obligation-1.org`; reprobuild-pm `issues/2026-12-10-agent-harbor-would-send-agent-written-tests-to-trusted-macos-and-windows-leases-that-confine-nothing-the-worker-s-user-can-read.md` |
| B2  | medium, gap, security           | RTX's default certified reuse names no registered-key store, key class or test-id-to-certificate mapping, which Reprobuild's Test-Certificates makes decisive. AH changes.                                                                                                                                          | agent-harbor `issues/2026-12-10-certified-reuse-names-no-key-store-key-class-or-test-id-mapping-for-reprobuild-certificates.org`                                                                                                                                                                                                 |
| A1  | medium, stale                   | MHS (and io-mon, following it) reads one "canonical" `__STACKABLE_BUSY` through `RTLD_DEFAULT`. The approved ABI v1 §3a has one instance per participant, read per client image. Reprobuild changes. The issue also covers MHS's stale "only after the operator approves v1".                                       | reprobuild-pm `issues/2026-12-10-io-mon-reads-one-canonical-stackable-busy-through-rtld-default-but-the-approved-abi-has-one-instance-per-client.md`                                                                                                                                                                             |
| A2  | medium, gap                     | CET credits the blessing variable with attributing the shim's own reads and entropy. The monitor does that only through the ABI §3a busy depth, which nothing in AH tracks. AH changes (Reprobuild's stale sentence is folded into A1).                                                                             | agent-harbor `issues/2026-12-10-command-execution-tracing-credits-the-blessing-variable-with-eliding-the-shim-s-own-reads-which-needs-abi-3a-that-nothing-tracks.org`                                                                                                                                                            |
| B3  | medium, gap                     | AH session baselines and instances keep alternates into the Reprobuild clone pool but are unregistered borrowers, which the pool's gc does not protect. AH changes. Reprobuild's side is the open interface issue `2026-11-21-the-shared-clone-pool-lock-and-foreign-refs-in-a-pool-are-not-a-stated-interface.md`. | agent-harbor `issues/2026-12-10-session-baselines-borrow-from-the-reprobuild-clone-pool-as-unregistered-leaves-whose-objects-its-gc-does-not-keep.org`                                                                                                                                                                           |

Each record says under `* Evidence` what the independent check changed.

## Deferred (checked, not filed: over the cap), ranked

1. **B5, medium, contradiction (both).** RTX's Reprobuild backend assumes Reprobuild runs an extension's test
   runner by test id, supports `discover`, and needs no push. Reprobuild's worker runs only nodes of the
   hydrated `repro.nim` graph, on operator-mapped repositories, with unpushed history bounded by a 64 MiB base
   pack (Distributed-Execution.md :247-252, :266-268; threat model :377). RTR-M0 already plans id selection and
   RTX events. Fix: RTX states the backend's constraints and that `discover` is unsupported there; RTR-M0
   specifies the id-to-selector mapping and the runners it covers.
2. **B4, low (medium once AH adopts the shared queue), contradiction (Reprobuild first, then AH).** AH refuses
   a registered branch's direct push to `agents` in `queue` mode (AGENTS.md :244-245; `land_queue.py`
   :1073-1110). The shared queue Reprobuild governs only warns (Agents-Landing-Queue.md LQ-5 :163-164,
   §5.2 :720-722, §5.3 :763-764), has no setting to keep AH's refusal, and reads `queue.toml`, not AH's
   `config.toml`. It also contradicts the org policy `policies/agents-landing-queue.md` :120-121, :686-687.
3. **A4, low, gap (Reprobuild mainly).** The ReproOS protocol's control that keeps the agent off `consent.sock`
   rests on AH's sandbox (RIP H3 row :124, :101-106), which ReproOS-Integration.md does not list among the
   provider's obligations. AH's Linux sandbox already hides the runtime directory in every posture
   (Local-Sandboxing-on-Linux.md :181) and carries a single socket per §5.4.2. What remains is RIP naming how
   `provider.sock` is carried, and a test that the sandbox denies the connect. This belongs as an addendum to
   reprobuild-pm `issues/2026-11-12-the-consent-channel-check-on-proc-pid-exe-does-not-authenticate-the-code.md`.
4. **A3, low, gap (both).** Under the experimental AgentHarborFS interpose transport, the shim's second daemon
   socket is not the blessed endpoint, and file operations are done by the daemon, so MHS :542-547 ("real
   paths below") does not hold. This fails closed (no publish).
5. **A5, low, contradiction (both).** CET :374-377 says the shim and the monitor "hook through one registry";
   MHS :529-531 says they do not coordinate yet. MHS :901-911 still holds nim-stackable-hooks participation
   for an ABI approval that has been given. Also, the ABI's end state puts the monitor "above" the other
   participants, while MHS's accepted consequences assume it is "below".
6. **A6, low, contradiction (AH).** ABI § "Rewrites" :297-300 puts rewrite-named files in `client`. ABI
   :651-655, CET and MHS list one `client` entry per preloaded library.
7. **B6, low, stale (AH).** WR :715-719 says Reprobuild cannot list a revision's projects. `projects list --at`
   exists (CLI/workspace.md :566, :597-605), and the issue WR cites is closed. The two listings agree in AH's
   case. Small Reprobuild doc nit at CLI/workspace.md :578.
8. **B7, low, stale (AH).** WR :208 names Reprobuild's retired `.repro/workspace.toml`; the current file is
   `.repro/workspace-state.toml` (Retired-Names.md :177). Reprobuild's own root-marker rules disagree
   (Workspace-Settings-Files §6 against SPI :259 and its code).

Not cross-repo, passed on as notes:

- AH's landing queue requests its GitHub App installation tokens with the `contents: write` permission
  only (`scripts/land_queue.py`, `GitHubApp.token`, :1172). Reprobuild's queue §13.3 notes that GitHub
  refuses an App's push that changes `.github/workflows/*` without the `workflows: write` permission, so a
  batch touching workflows could not land through AH's queue as configured.
- AH's queue strips session handles from merge messages on public repositories. Reprobuild's shared queue names
  the session in every merge message.

## Could not check

- metacraft-dev-guidelines `policies/branching-policy.md`, and whether the agents-landing-queue policy
  amendment that Reprobuild drafts has landed.
- AH's live landing store (`landing/agent-harbor/config.toml`): whether `mode = "queue"` is set today (B4).
- Whether AH baselines on real hosts carry alternates into pools where Reprobuild maintenance runs with the
  two-week window, and whether session-subset preparation is enabled on the fleet (B3 exposure).
- Which `repro` release AH pins, and whether it already has `projects list --at` (B6).
- Reprobuild DE M2 (remote goal driver, Windows build user) and AH's RTX backend are not built, so B1, B2 and B5
  were judged against the specs only.
- AH's build-tool monitor blessing is not on `agents` (it is on `rq-ahsbx/monitor-blessed-daemon-v2`), so the
  AH side of the MHS ↔ CET pair was checked against the spec only.
- Reprobuild MacOS-Monitoring.md beyond what MHS cites.
