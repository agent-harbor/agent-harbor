<!-- cspell:words Decentralised Graphene Halium ROSHM ROSIM ROSMCAT ROSMOB ROSMSH ROSPC ROSWEB Waydroid decentralised newspec -->

# Report: new ReproOS specifications (2026-12-01)

Clones used: `~/spec-writing/reprobuild-pm`, `~/spec-writing/metacraft-pm`,
`~/spec-writing/input-magic-pm`, each synced to `latest` before each push. Nothing
was written to `reproos` or `reprobuild` (both public). All specs carry Draft design /
Open design problem status lines; none claims approval or implementation.

## 1. Files and commits, with requirement ids

### reprobuild-pm (`latest`, final tip `5a5c9cb9`)

| Commit     | Change                                                                                                                                                                                                                                                | Requirement ids                                                                                 |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| `66a0ee24` | `spec/ReproOS-Roaming-Profiles.md`: new `ROAM-AREQ7`, new § "Group connectivity modes", "team/project" → "group" in the VPN onboarding section and the acceptance contract; `milestones/ReproOS-Roaming-Profiles.milestones.org` new RR6, RR5 wording | 6: ROAM-AREQ7                                                                                   |
| `fc0c1e48` | "team" → "group": Installer PRD §5.3, Product Vision (researcher-pool sentence), Web-Site `ROSWEB-AREQ7`/`ROSWEB-AREQ8`, the web-site milestones                                                                                                      | 6                                                                                               |
| `895c3f00` | new `spec/ReproOS-Personal-Cloud.md`, `milestones/ReproOS-Personal-Cloud.milestones.org` (ROSPC-M0..M10, MS-1 set)                                                                                                                                    | 3: ROSPC-AREQ1..6 (AREQ6 is a non-negotiable constraint), PROP1..3                              |
| `83f15df9` | Personal cloud: decisions relabelled to broker ids; ROSPC-M0 records the confidential-VM path for each provider                                                                                                                                       | 3                                                                                               |
| `9efdfa53` | new `spec/ReproOS-Input-Magic.md`, `milestones/ReproOS-Input-Magic.milestones.org` (ROSIM-M0..M5); Installer PRD §4.2 note                                                                                                                            | 5: ROSIM-AREQ1, PROP1                                                                           |
| `4fa86350` | new `spec/ReproOS-Hardened-Mode.md`, `spec/ReproOS-Hardened-Mode-Threat-Model.md`, `milestones/ReproOS-Hardened-Mode.milestones.org` (ROSHM-M0..M9, MS-1 set); Installer PRD §3.1 screen 3a; Configuration-Architecture new §2.6                      | 4: ROSHM-AREQ1..4 (AREQ3 is a non-negotiable constraint), PROP1..4                              |
| `c3c5607a` | issue `issues/2026-12-01-no-spec-owns-runtime-confinement-of-applications-and-services-in-standard-reproos.md`                                                                                                                                        | 4                                                                                               |
| `43778e57` | new `spec/ReproOS-Mobile.md`, `spec/ReproOS-Mobile-Shell.md`, `milestones/ReproOS-Mobile.milestones.org` (ROSMOB-M0..M11, ROSMSH-M0..M5)                                                                                                              | 1: ROSMOB-AREQ1..3, PROP1..3; ROSMSH-AREQ1..4                                                   |
| `58b4290d` | new `spec/ReproOS-Mobile-Catalog.md`, `spec/ReproOS-Mobile-Device-Management.md`, `milestones/ReproOS-Mobile-Catalog.milestones.org` (ROSMCAT-M0..M12); `typos.toml` allows "udid"                                                                    | 2: ROSMCAT-AREQ1..5 (AREQ4 is a non-negotiable constraint), PROP1..3, invariants ROSMCAT-I1..I3 |
| `5a5c9cb9` | Product Vision: catalog tiers 5 and 6, out-of-scope update, personal cloud versus the excluded control plane; feasibility study: banner recording what is superseded, "team" → "group" in §7, a duplicated list number fixed                          | 1, 2                                                                                            |

DRY note: the operator's sentence "On a native ReproOS phone installation, we should be
able to control all behaviors and settings on the phone" is a single areq, `ROSMCAT-AREQ5`,
in the catalog spec. `ReproOS-Mobile.md` links to it and owns its platform side.

### input-magic-pm (`latest`)

| Commit    | Change                                                                                                                                                                                                                                                                                                                                                      | Requirement ids |
| --------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------- |
| `cf170d1` | `spec/Authoritative-Requirements.md`: new IM-AREQ22 (clipboard shared across the user's devices) and IM-AREQ23 (pointer travels to devices placed nearby, where the hardware can detect it); `spec/First-Layer.md` out-of-scope line; `spec/README.md` range; new `milestones/2026-12-01-Cross-Device-Clipboard-And-Proximity.milestones.org` (IM-M10..M12) | 5               |

Deviation from the brief: the brief said Input Magic had no home. It has one: a private
pm repository, `input-magic-pm`, which owns its requirements. Its capabilities therefore
went there; reprobuild-pm owns only the ReproOS integration (ROSIM-AREQ1).

### metacraft-pm (`latest`)

| Commit    | Change                                                                                                 |
| --------- | ------------------------------------------------------------------------------------------------------ |
| `7a71583` | issue `issues/2026-12-01-the-shared-vpn-specs-have-no-decentralised-metadata-protecting-group-mode.md` |

## 2. Amendments (places where an existing document said something different)

1. **`Marketing/ReproOS-Product-Vision.md` § "Out of scope for v1".** It said: "Mobile /
   phone variant. v1 is desktop + workstation only." It now says the ReproOS phone and
   phone management are specified and planned, that v1 is desktop + workstation, and that
   their place after v1 awaits newspec-1. Why: requirements 1 and 2.
2. **Product Vision § "The four catalog tiers"** is now **"The catalog tiers"**, with six
   tiers: Tier 5 (Android) and Tier 6 (iOS-origin) rows link to the catalog spec. Why:
   requirement 2.
3. **Product Vision, the "universal managed-cloud control plane" bullet.** It now adds that
   a personal cloud server is not such a control plane. Why: requirement 3.
4. **`Marketing/ReproOS-Mobile-And-Handhelds-Feasibility.md`.** It recommended a
   Linux-userland phone (mainline, or Halium/GKI with Waydroid/ATL) and said "keep iOS
   scoped to developer/open-source recomposition" and "do not claim iOS". A new banner now
   states which parts the new specs supersede and which analysis they rely on:
   - superseded: the §1 phone verdicts and matrix rows, the §4.2 H2/H3 phone tiers,
     phases 3–4 of §8, the §5.1–5.2 phone shell and ELF hot patching, the §5.3 phone
     runtimes, the §1/§7 iOS restraint (widened; the ban on claiming App Store binary
     support stands), and the §2.1 per-profile Android sandboxes in `home.nim`;
   - kept and relied on: §2.3, §3.1–3.3, §4.1, §5.4 and §6.2.

   The §3.2 FairPlay policy is now normative as ROSMCAT-I1. Handhelds (H1) remain the
   study's analysis only. §7's "Team" subscriptions now read "Group". Why: the operator's
   Android-based and iOS decisions.

5. **`spec/ReproOS-Roaming-Profiles.md`.**
   - ROAM-AREQ5 is unchanged. ROAM-AREQ7 is appended (ids are append-only).
   - "team/project" now reads "group" in the shared-VPN section and the acceptance
     contract.
   - One added sentence maps a ReproOS group to the shared service's team/project network.

   Why: requirement 6.

6. **`spec/ReproOS-Installer-PRD.md`.**
   - §5.3 "team/project networks" now reads "group networks".
   - §3.1 gains screen **3a** (the hardened-mode question) and an 11-screen note.
   - §4.2 now says input-magic is base system, not a catalog activity.

   Why: requirements 4, 5 and 6.

7. **`spec/ReproOS-Configuration-Architecture.md`.** New §2.6, "Hardened mode" (the
   `securityMode` variant). Why: requirement 4.
8. **`Marketing/ReproOS-Web-Site.md` ROSWEB-AREQ7 and ROSWEB-AREQ8, plus
   `milestones/2026-11-17-ReproOS-Web-Site.milestones.org`.**
   - "Automatic Personal & Team VPN" now reads "Automatic Personal VPN & Groups".
   - "Personal and Team subscription" now reads "Personal and Group subscription".
   - "consumer & team page" now reads "consumer & group page".

   **Operator check:** if "Team" was the name of a subscription tier rather than the
   collaboration network, revert this wording. A deployed site that says "Team" will need
   a copy update.

9. **input-magic-pm `spec/First-Layer.md`.** Clipboard sharing was out of scope because it
   was "not stated as a requirement". It is now IM-AREQ22, still for a later layer. Its
   Authoritative-Requirements intro says requirements stated later carry their date.
10. **Agent Harbor "team"** (`Organizations-and-Teams.md`, `ah team`) is not renamed.
    None of the new specs touches both concepts.

Amendments that are planned but not made. Each is a deliverable in the named milestone;
the owning specs are not edited yet:

- `ReproOS-Agent-Integration-Protocol.md`: a delegate host on the desktop executor and a
  host-to-host link (ROSMOB-M0).
- `Deploy-Agent.md`: stage-only apply for the phone, and the phone added under Consumers
  (ROSMOB).
- `ReproOS-Remote-Attestation.md`: an AVB/TEE key-attestation backend, and the Android
  counterpart of §4.1/§4.2 (ROSMOB).
- `Remix-Protocol.md` § Compatibility: the platforms `androidStock`/`iosStock`; I-5/I-6
  assume atomic generations, which stock phones lack (ROSMCAT-M0).
- `Home-Profile-Intent-Layer.md` `hosts:` and Add-On §8.2: a `device:` key and a
  `deviceClass()` predicate (ROSMCAT).
- `ReproOS-Cloud-Image-Threat-Model.md` §1.2: it excludes the confidential-VM tier and a
  malicious hypervisor, both of which the personal cloud requires (ROSPC-M0).
- Cloud Images M1: metadata SSH-key enrollment is disabled for the personal server
  (ROSPC).

## 3. Implementation plan

- **reprobuild-pm milestones:**
  - `ReproOS-Mobile.milestones.org`: ROSMOB-M0..M11 and ROSMSH-M0..M5. The shell
    experiments E1–E6 settle the practical level of multitasking.
  - `ReproOS-Mobile-Catalog.milestones.org`: ROSMCAT-M0..M12.
  - `ReproOS-Personal-Cloud.milestones.org`: ROSPC-M0..M10.
  - `ReproOS-Hardened-Mode.milestones.org`: ROSHM-M0..M9.
  - `ReproOS-Input-Magic.milestones.org`: ROSIM-M0..M5.
  - `ReproOS-Roaming-Profiles.milestones.org`: RR6 (new), RR5.
- **input-magic-pm:** `2026-12-01-Cross-Device-Clipboard-And-Proximity.milestones.org`
  (IM-M10..M12).
- **Issues:**
  - reprobuild-pm `issues/2026-12-01-no-spec-owns-runtime-confinement-of-applications-and-services-in-standard-reproos.md`;
  - metacraft-pm `issues/2026-12-01-the-shared-vpn-specs-have-no-decentralised-metadata-protecting-group-mode.md`.

## 4. Questions written to the broker inbox (all `Priority: high (new specification)`)

| Id         | Question                                                                                                                                                                                                                                                                     | Blocks                                                                                                                                   |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| newspec-1  | Roadmap placement of all six capabilities. Recommended: v1 stays desktop; then Input Magic, the Android catalog with stock-Android management, hardened mode (after its audit), personal cloud (VPN-only first), the native phone, iOS management, and decentralised groups. | Vision "Out of scope for v1", Status-Taxonomy roadmap, ordering of every new plan, hardened-mode first release, personal-cloud placement |
| newspec-2  | Android base: AOSP, GrapheneOS-derived (recommended) or LineageOS                                                                                                                                                                                                            | ReproOS-Mobile § "The Android base", "Supported devices"; ROSMOB-M0/M1                                                                   |
| newspec-3  | Whose Apple signing identity signs apps on the user's iPhone (the user's own is recommended)                                                                                                                                                                                 | Device-Management § "Stock iOS" → "Signing identity"; the iOS milestones                                                                 |
| newspec-4  | Personal cloud hosting: Metacraft-operated on confidential VMs, the user's own provider account, or both (recommended)                                                                                                                                                       | Personal-Cloud § "Hosting model", abuse handling; the provisioner milestone                                                              |
| newspec-5  | Hardened-mode isolation technology: Xen, KVM with a minimal Rust VMM (recommended), or a hybrid                                                                                                                                                                              | Hardened-Mode § "Isolation technique", "The host domain"; threat model §5 and §8; ROSHM-M0/M1                                            |
| newspec-6  | Decentralised group VPN: run a metacraft-pm research milestone now (recommended), or wait                                                                                                                                                                                    | Roaming § "Group connectivity modes", RR6; the metacraft-pm issue                                                                        |
| newspec-7  | Google Play access for the catalog: none is recommended                                                                                                                                                                                                                      | Mobile-Catalog § "Tier 5" sources                                                                                                        |
| newspec-8  | Patching and re-signing proprietary APKs for the user's own phone: recommended to allow, with the patch shareable and the binary never                                                                                                                                       | Mobile-Catalog § "Modified apps" bridge path                                                                                             |
| newspec-9  | A Metacraft-provided subdomain for public personal-cloud sites: recommended to offer both, with the user's own domain preferred                                                                                                                                              | Personal-Cloud § "Public exposure grant" → "Domain names"                                                                                |
| newspec-10 | Google services on the ReproOS phone: none, with sandboxed Play as an opt-in (recommended)                                                                                                                                                                                   | ReproOS-Mobile § "Google services"; the compatibility corpus                                                                             |

Each spec states its working assumption at the place it blocks, labelled with the
question id. Decided without asking, as ordinary design: the default stock-Android
management mode (`adb`, with `companion` offered), and that a group's connectivity mode
does not change in place.

## 5. Not verified, and the bundle file list

- metacraft-pm was cloned; I read the Shared-VPN specs at `67cfb11`. The metacraft-pm
  `spec/Shared-VPN-Service.md` §4.1 still says "team/project". That is the shared
  service's own term, and the roaming spec maps it to "group".
- **Links into checkouts this workspace doesn't have** (`agent-harbor`, `codetracer-pm`,
  `metacraft-dev-guidelines`):
  - agent-harbor targets were checked against `~/ah/dev/agent-harbor-wt-spec-review`;
  - codetracer-pm targets (Layout-System, Auto-Hide-Panes) were checked against
    `origin/latest` of `~/m/dev/codetracer-pm`;
  - the `../../metacraft-dev-guidelines` policy links follow the repository convention
    but were not resolvable here.
- **Gates run on the final tree:** markdownlint, typos, and the repository's
  `milestone_status_table_agrees_with_sections`, `property_drawers_follow_headings`,
  `repomix_includes_all_resolve` and `cross_repo_links_resolve` (all pass). I also ran a
  local anchor check.
- **`just spec_status_lines_use_taxonomy` fails, but not because of my files.** Five
  existing specs from other sessions fail it: Agents-Landing-Queue,
  Codetracer-Nix-Package-And-AppImage-From-The-Repro-Graph, Package-Signals-And-Gates,
  RunQuota-Memory-Caps and Xcode-Foreign-Execution-Profile. All the new specs pass.
- **The repository's repro-managed hooks do not run the markdownlint/typos pre-commit
  gates.** I ran them by hand. The pre-push gate refuses a dirty tree, so I pushed from a
  clean worktree at the same commit; nothing was skipped and `--no-verify` was not used.
- **Over the ~400-line guideline:** ReproOS-Mobile.md (about 495 lines), ReproOS-Hardened-Mode.md
  (about 490) and ReproOS-Personal-Cloud.md (about 450).
- **Minor findings not filed:** `spec/Language-Conventions/Kotlin.md` uses "Tier 1" in a
  sense unrelated to catalog tiers, and the agent protocol's status block carries dated
  drafting history.

**Spec files for the review bundles:**

- reprobuild-pm `spec/`:
  - `ReproOS-Mobile.md`
  - `ReproOS-Mobile-Shell.md`
  - `ReproOS-Mobile-Catalog.md`
  - `ReproOS-Mobile-Device-Management.md`
  - `ReproOS-Personal-Cloud.md`
  - `ReproOS-Hardened-Mode.md`
  - `ReproOS-Hardened-Mode-Threat-Model.md`
  - `ReproOS-Input-Magic.md`
  - `ReproOS-Roaming-Profiles.md` (ROAM-AREQ7 and the group sections)
- with their `milestones/*.milestones.org` listed in §3;
- context for the bundles: `ReproOS-Installer-PRD.md` §3.1, `ReproOS-Configuration-Architecture.md`
  §2.6, `Marketing/ReproOS-Product-Vision.md`, `Marketing/ReproOS-Mobile-And-Handhelds-Feasibility.md`;
- input-magic-pm `spec/Authoritative-Requirements.md` (IM-AREQ22/23);
- metacraft-pm: the issue above.
