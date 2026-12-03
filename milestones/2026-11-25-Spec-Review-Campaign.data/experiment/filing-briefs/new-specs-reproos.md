<!-- cspell:words Halium Qubes ROSWEB activies decentralised dockable harndened imrove neighbours newspec packges publically -->

# Write the new ReproOS specifications (operator task, 2026-12-01)

You are the spec-writing session for six new ReproOS requirements. The operator wants them captured in the specs
according to the spec-writing guidelines, with new bundles created or existing ones updated, and wants the
specs finalized for planning sooner. You write specs and plans only: you implement nothing. The manager
(`spec-review`, window `management:49`) launched you and reviews your work.

## The requirements, in the operator's words

> 1. ReproOS will have a mobile version. It will be based on Android and will offer many/all android apps, but it
>    will try to excel at what reprobuild is good at - offering you to modify the OS by prompting an agent (the agent
>    will then use one of your desktop computers to build and test the changes that you request and eventually will put
>    them on your phone). It will try to be able to run apps from other OSes as much as it is practical. It will try to
>    innovate in the desktop shell of the phone with better support for multi-tasking, an UI paradigm that feels like the
>    dockable panes of CodeTracer except extended to multiple workspace screens (so apps can run it tabs, you can split
>    the screen, you can put them in auto-hide panes on the screen edges, or you can swipe the whole screen to move to
>    another similarly arranged other screen). All of this may be tricky as multi-tasking is limited on phones, but we
>    can experiment to see what levels of multi-tasking will end up being practical.
> 2. I already talked with one session asking whether the ReproOS catalog can be extended to cover Android and iOS
>    apps. I'm not sure if the session already put something in the specs regarding this. I'm making the decision that we
>    should try to implement both in the catalog with what's practical as portability across OSes. A user should be able
>    to manage their phones by controlling what's being installed on them by describing the configuration on one of their
>    desktop computers. Then develop mode and similar tricks are used to implement the equivalent of a user-defined app
>    store, so the user can put modified apps on their existing Android and iOS devices (as much as the practical
>    limitations allow us). On a native ReproOS phone installation, we should be able to control all behaviors and
>    settings on the phone.
> 3. ReproOS will offer cloud services backed by privacy preserving ReproOS instances. Imagine the user going through
>    the setting in their ReproOS profile and selecting that they would like to have a RocketChat server, a wordpress
>    site, a personal media server, etc. There are some Linux distros which exist to make this easy by acting as
>    appliances with graphical UIs for installing server packges. ReproOS offers the same, but powered straight from the
>    user desktop and preserving full privacy for the user. When the user make changes in the configuration, we spin up
>    from them a ReproOS instance in the cloud which will act as their personal server. They can decide whether it's
>    visible only in their personal VPN or publically. The instance becomes part of the user's fleet described in their
>    roaming reprobuild config, so the user can make changes to the configuration at any time. Everything that happens on
>    this machine is not accessible to our team. It goes without saying that all deployed services are just regularly
>    configured reprobuild packages and services behind the scenes.
> 4. ReproOS offers a hardened mode. It's selected during installation. The user is asked a simple question whether
>    they store highly sensitive information on their computer or whether the manage important credentials or funds on
>    the computer and they are willing to pay a small price of inconvenience and performance to imrove their security. If
>    the user picks this option, ReproOS is configured with techniques similar to those employed by the QubesOS project,
>    creating high guarantees that zero day exploits in the software used by certain activies won't be able to access the
>    highly protected sensitive information. PLease note that ReproOS is always harndened in all modes, but other mode is
>    not willing to pay the price in performance and convenience while this mode does.
> 5. Input Magic is pre-installed and enabled by default on ReproOS. It automatically implements things like clipboard
>    sharing across the user's devices and mouse pointer travelling across the devices when they are placed nearby (and
>    the hardware can detect this).
> 6. When groups (the new names for teams) are created in ReproOS, they feature the option to be connected through the
>    metacraft labs VPN with a centralized broken or through a fully decentralized VPN that offers even metadata leakage
>    protection. The concrete technologies for this will be specified later.
>
> So, all of these new requirements should be captured in the specs according to our spec writing guidelines. You
> should use sub-agents for this. Some new bundles may be created, while others updated. The bundles should be
> reviewed as soon as possible. Any questions that arise during the initial spec creation or the post-review process
> goes in the question asking session with higher priority (this is a general principle - I'd like new specs to be
> finalized for planning sooner)

Decision recorded: the ReproOS catalog covers Android and iOS apps, with what is practical as cross-OS portability
(requirement 2). The words "mobile version is based on Android" decide between the two designs below.

## Where it goes (a scout read the newest text; treat paths as unverified until you read them)

All of it belongs in the private repository **reprobuild-pm** (mainline `latest`; read it from `origin/latest`: the
operator's checkout at `~/ah/dev/reprobuild-pm` is thousands of commits behind, so do not use or modify it. Make your
own clone: `git clone` from its remote into a new directory under `~/spec-writing/`, and work and push from there).
`reproos` and `reprobuild` are PUBLIC: write nothing there, and never cite private specs from public text.

| Topic                      | Place                                                                                                                                                                                                    | Link to, do not restate                                                                                                                                                                                                                                                               |
| -------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1 Mobile edition           | new `spec/ReproOS-Mobile.md`; new `spec/ReproOS-Mobile-Shell.md` if the shell is large; update `Marketing/ReproOS-Product-Vision.md` ("Out of scope for v1: mobile")                                     | `Marketing/ReproOS-Mobile-And-Handhelds-Feasibility.md`, `ReproOS-Agent-Integration-Protocol.md`, `Deploy-Agent.md`, `ReproOS-Remote-Attestation.md`, agent-harbor `Executor-Enrollment.md`                                                                                           |
| 2 Catalog: Android and iOS | new `spec/ReproOS-Mobile-Catalog.md`; extend the catalog tiers in the Product Vision; device management in terms of `System-Profile-And-Infra-Apply.md` and `ReproOS-Configuration-Architecture.md` §2.3 | `External-Package-Catalog-Adapters.md`, `Remix-Registry.md`, the feasibility study's FairPlay policy (§3.2)                                                                                                                                                                           |
| 3 Personal cloud services  | new `spec/ReproOS-Personal-Cloud.md`                                                                                                                                                                     | `ReproOS-Roaming-Profiles.md` (fleet, roaming config), `ReproOS-Cloud-Image-Provider-Matrix.md`, `ReproOS-Cloud-Image-Threat-Model.md`, `ReproOS-Remote-Attestation.md` (the vendor-cannot-access claim), `External-Package-Catalog-Adapters.md`; the Shared-VPN specs for visibility |
| 4 Hardened mode            | new `spec/ReproOS-Hardened-Mode.md`; one question in `ReproOS-Installer-PRD.md` §3.1; a section in `ReproOS-Configuration-Architecture.md` §2.3                                                          | `spec/ReproOS.md` "Threat model", `Sandbox-And-Monitoring.md`, Remote-Attestation §9.1                                                                                                                                                                                                |
| 5 Input Magic              | new `spec/ReproOS-Input-Magic.md` (no home exists); link it from the Installer PRD §4.2 or Configuration-Architecture §4                                                                                 | the Roaming spec's shared-VPN section for transport and device identity                                                                                                                                                                                                               |
| 6 Groups and VPN           | extend `ReproOS-Roaming-Profiles.md` `ROAM-AREQ5` and "Shared VPN onboarding": append a NEW requirement id (ids are append-only, PM-37); leave the concrete decentralised technology to metacraft-pm     | the metacraft-pm Shared-VPN specs (`Shared-VPN-Service.md`, `-Control-Plane.md`, `-Data-Plane.md`); clone metacraft-pm if you can, and say so if you cannot                                                                                                                           |

Conflicts you must resolve in the specs (the operator's decision above wins; report each as an amendment, below):

- The feasibility study places Android apps on a Linux phone (Halium or mainline) and says "do not claim iOS
  support". The operator now wants an **Android-based** ReproOS phone, an Android and iOS **catalog** and a managed
  user-defined store. The new specs state the ideal design; the study is brought in line or marked as the superseded
  research it is, in a way that keeps its still-valid analysis (FairPlay policy, tiers) and links the new specs.
- `Marketing/ReproOS-Product-Vision.md` "Out of scope for v1": the mobile variant is no longer simply out of scope.
  State what is v1 and what is later, as the operator's plan allows. If the sequencing is the operator's to decide,
  ask (below), do not invent it.
- "Team" becomes "group" in ReproOS text (`ReproOS-Roaming-Profiles.md` VPN onboarding and acceptance contract,
  milestone RR5, `ROSWEB-AREQ8`, the study's §7). In agent-harbor, "team" is an organisation concept
  (`Organizations-and-Teams.md`, `ah team`): do not rename it; ask if a spec you write touches both.

## Rules

- **Read first**: the reprobuild-pm `AGENTS.md`; `spec/Status-Taxonomy-And-Roadmap.md` (every `spec/*.md` needs a
  `Status:` line in its first 40 lines, starting with a taxonomy label, and `just spec_status_lines_use_taxonomy`
  enforces it); `Design-Review-Guide.md`; `metacraft-dev-guidelines/policies/` `recording-issues.md`,
  `public-docs-referencing-specs.md`, `project-management-repositories.md` (PM-24 direct push to `latest`, PM-26 sync
  first, PM-37 ids append-only); and `ah-lib/guides/Spec-Driven-Development.md` (in
  `~/ah/dev/agent-harbor-wt-spec-review`).
- **The spec describes only the ideal design**: no history, no "previously", no mention of the review or the
  operator's chat. Every requirement gets a `PREFIX-AREQn` id in the style of its neighbours, stated once at its
  owning place and linked from elsewhere (DRY). Do not inflate: a rule already described stays as it is.
- **An agent never approves a spec**: every new spec carries `Status: Draft design` (or the label that fits), never an
  approved status.
- **Plan, do not build.** Record the implementation obligation in milestones files
  (`milestones/<Name>.milestones.org`, per `specs/Milestones-Files.md` in agent-harbor; create one per feature, or
  extend `ReproOS-Roaming-Profiles.milestones.org` RR5) and, for defects found in existing specs, in `issues/`.
  Every spec commit names its plan.
- **Use sub-agents** to draft: up to three at once, each owning different files. You read the result, check DRY
  across them, resolve the conflicts above and commit. Sub-agents never commit or push.
- **Questions go to the broker with high priority, and you do not wait.** When a point needs the operator (v1 versus
  later, which Android base, hardened-mode isolation technique, the decentralised VPN choice, anything the specs
  leave open), write one file per decision to
  `~/ah/dev/agent-harbor-wt-spec-review/milestones/2026-11-25-Spec-Review-Campaign.data/questions/inbox/newspec-<n>.md`.
  First line `Priority: high (new specification)`; then the question in one or two sentences, the spec and section
  it blocks, the options with their consequences, your recommendation and the drafted wording for it. Carry on with
  the rest. Do not commit that directory; the broker owns it.
- Land through the repository's rules: spec repository `latest`, fast-forward push from your clone after syncing, the
  repository's pre-push gate, never `--no-verify`. One commit per spec file or coherent change, multiline
  Conventional Commits explaining why, **no attribution trailers**. Public repositories get nothing.
- Heavy builds take `~/dotfiles/bin/heavy-slot -- <one step>` (main-manager, 2026-12-01: same lock, 90 minute timeout built in, first come first served; plain `flock` jumps the queue); kill processes by PID, never `pkill`; no
  `rm` in a combined command; do not turn off Nix automatic garbage collection.
- You run no `ah ask` and no browser reviews. The manager creates the review bundles from your files afterwards.

## Report (print it and write `~/spec-writing/report-reproos-new-specs.md`)

1. The files you created or changed, with commit ids, and for each requirement the AREQ ids.
2. **Amendments**: each place where an existing spec said something different (file and section, what it said, what it
   says now, why). The operator must know every one.
3. The milestones files and issues that record the implementation plan.
4. The questions you wrote to the broker's inbox (ids and one line each) and what each blocks.
5. Anything you could not verify (for example the metacraft-pm specs), and the list of spec files for the bundles.
