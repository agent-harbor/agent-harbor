# Agent Harbor Electron

<!-- cspell:words AHE ah-node SecCodeCopySelf SecCodeCheckValidity SecCodeCopySigningInformation kSecCodeInfoIdentifier kSecCodeInfoTeamIdentifier electronDist -->

## Overview

Agent Harbor builds its own Electron from source: the upstream release the app pins,
plus a small patch set. Every package that ships the Electron app (the macOS DMG and
fleet bundle, the Linux packages and AppImage, the Windows MSI) uses that build instead
of upstream's prebuilt archive. The build serves three goals:

1. **A gated Node.js entry point** (macOS). Only one separately signed executable,
   `ah-node`, can start the framework's own Node.js. The app's `RunAsNode` fuse stays
   off, as [Sensitive-Store-Key-Custody.md § Tier 1](Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code)
   requires, so the app and its helpers still never run as a general interpreter.
   `ah-node` is the macOS app's only Node.js runtime. There is no interim
   separate runtime: macOS releases wait for AHE-M3 (operator, 2026-12-06).
2. **Looking like a normal browser** to sites that detect automation, where the cause
   is in the Electron or Chromium binaries rather than in application code.
3. **Real browser chrome** (address bar, back, forward, reload, the page's origin) in
   browser sessions handed to the user.

The operator decided this on 2026-12-06 (ZK, relayed by voice-mgr), after the
2026-11-25 decision of the Sensitive-Data-Sources owner to keep `RunAsNode` off, and
approved this spec and its plan the same day: _Approved 2026-12-06 by ZK (BPP AHE)._ The
plan is [Agent Harbor Electron](../milestones/2026-12-06-Agent-Harbor-Electron.milestones.org)
(namespace AHE).

This spec has three parts with different reviewers: **Build and release** (the
packaging owner), **The ah-node gate** (the Sensitive-Data-Sources owner reviews it)
and **Browsing** (the operator reviews it directly; it changes how the browser
automation specs use Electron and real Chrome).

## Authoritative Requirements

### AHE-AREQ1: Every shipped Electron app runs Agent Harbor's own Electron build `[status:approved]`

_Approved 2026-12-06 by ZK (BPP AHE)._ ☐ Not implemented (AHE-M1 to AHE-M4).

Every package that ships the Electron app uses Agent Harbor's build of the Electron
release the app pins, made from upstream's source at that release's tag plus the
patch set in this repository. No package ships upstream's prebuilt Electron once its
platform's build is available (AHE-M2 for macOS, AHE-M4 for Linux and Windows).
_Why:_ the gate (AHE-AREQ2) and any binary-level browsing change (AHE-AREQ3) need a
patched framework, and a patch is only shipped if we build it.
_Observed by:_ the packaged framework's version string and its
`AgentHarborElectronBuild` marker (the patch set's hash, written by the build), read by
the release checks; the release job failing when the dist it is given lacks the marker.

### AHE-AREQ2: Only `ah-node` can start the framework's Node.js on macOS `[status:approved]`

_Approved 2026-12-06 by ZK (BPP AHE)._ The gate's design awaits the
Sensitive-Data-Sources owner's review (AHE-S1). ☐ Not implemented (AHE-M3).

See [The ah-node gate](#the-ah-node-gate). The `RunAsNode` fuse stays off in the
shipped app on every platform. On macOS the framework starts Node.js only for a
process whose own valid code signature has the identifier
`com.agentharbor.AgentHarbor.ah-node` and Agent Harbor's team identifier. `ah-node`
carries only V8's entitlements, no `keychain-access-groups` and no
`application-groups`, and the key-custody service does not accept it.
_Why:_ Sensitive-Store-Key-Custody.md's Client hardening, and the Sensitive-Data-Sources
owner's conditions of 2026-11-25: the code that runs arbitrary JavaScript must not be a
binary the service trusts. Only Agent Harbor's Developer ID can produce a signature that
passes the gate.
_Observed by:_ the gate's tests ([Testing](#testing)); `ELECTRON_RUN_AS_NODE=1` with the
app's executable or any Helper starting the GUI, not Node.js; `codesign -d
--entitlements :-` on `ah-node`.

### AHE-AREQ3: Browsing changes are measured against a stock Chrome control `[status:approved]`

_Approved 2026-12-06 by ZK (BPP AHE)_, the [Browsing](#browsing) part as written.
☐ Not implemented (AHE-M5).

A change for anti-detection is made only for a difference measured between the
Electron automation host and the installed stock Google Chrome on the same page. Each
change says which measured difference it removes, and its test shows the difference
gone. A difference that application code can remove is removed there, not by a patch.
_Why:_ the open issue
`issues/2026-11-18-sites-detect-and-block-the-electron-automation-browser-under-playwright.org`
has no measured signal yet; patching Chromium blind costs a rebase on every upgrade for
no known gain.
_Observed by:_ the measurement report (AHE-M5) listing each difference and its fix.

## Build and Release

### Version policy

- The app pins one upstream Electron release (`electron-app/package.json`), and the
  build uses exactly that tag. The first build is the Electron 44 release that
  [Packaging.md PKG-AREQ7](Packaging.md) and PKG-AREQ9 already target (the Agent
  Harbor nixpkgs fork's current 44.x).
- Security releases of the pinned major are taken within 14 days of their upstream
  release. A major is left before upstream stops supporting it (upstream supports its
  three newest majors).
- A build is identified as `<upstream version>-ah.<n>`; `n` counts patch-set changes
  on the same upstream version.

### Patch set

The patches live in this repository under `electron/patches/`, as a numbered series
applied with `git am` on the upstream tag, with `electron/build.toml` naming the
upstream tag and the build arguments. Each patch's header says what it changes, why,
and which test covers it.

- **Rebase policy.** On every version change the series is reapplied. A patch that no
  longer applies is rebased by hand and its test rerun; a patch whose change upstream
  now carries is dropped. The build fails rather than skip a patch.
- **Upstream.** A patch that is useful outside Agent Harbor is offered upstream through
  the guidelines' upstream-patch process. The gate is Agent Harbor-specific and stays
  ours.
- **Minimal by design.** The set starts with the gate alone. Browsing patches join only
  under AHE-AREQ3.

### Build executors and CI

- **Where it builds.** A dedicated workflow, `electron-build.yml`, dispatched with an
  upstream version and the patch-set revision, builds one platform per job. It runs on
  persistent build executors, never on ephemeral runner VMs, and never inside
  `release.yml`. Electron's build is Chromium-scale: Chromium asks for at least 100 GB
  of free disk and more than 16 GB of RAM, and the checkout alone takes 30 minutes or
  more ([Chromium's Linux build instructions](https://chromium.googlesource.com/chromium/src/+/main/docs/linux/build_instructions.md)).
  An executor needs at least 250 GB free for the checkout, its build output and a
  local build cache, and 64 GB of RAM or more. The darwin-arm64 build needs a Mac with
  the Xcode version the Electron branch requires. Which hosts these are is recorded in
  the operator's dotfiles, not here.
- **Caching.** The source checkout and the build cache persist on the executor between
  builds, so a patch-only change rebuilds incrementally. Full and incremental build
  times are measured in AHE-M1 and recorded in the plan.
- **Outputs.** Each job produces the dist archive in upstream's layout
  (`electron-v<version>-<platform>-<arch>.zip`), its SHA-256 and the symbol files. They
  are stored in the organisation's S3 artifact store under
  `electron/<upstream version>-ah.<n>/`, and `electron/build.toml` records the hash of
  each archive.

### Release integration

- `release.yml` and the fleet signing job fetch the recorded archive, check its hash
  and pass the unpacked directory to electron-builder as `electronDist`; `electronVersion`
  stays the upstream version. The fuses are flipped and the app is signed and
  notarized as today.
- `nix/macos-app.nix` fetches the same archive by its recorded hash instead of
  upstream's.
- Development keeps upstream's `electron` npm package for speed. CI's Electron tests run
  against our build once it exists, so a difference shows up before a release.
- A platform whose build is not yet available keeps upstream's prebuilt Electron, and
  its release checks say so.

## The ah-node gate

_Reviewed by the Sensitive-Data-Sources owner (subs-mgr) before it ships (AHE-S1)._

- **The patch.** The framework gains one exported entry point that starts Node.js the
  way `ElectronInitializeICUandStartNode` does, without its `RunAsNode` fuse check, after
  checking the calling process:
  1. `SecCodeCopySelf` and `SecCodeCheckValidity` with default flags: the process's
     own code signature is valid;
  2. `SecCodeCopySigningInformation`: `kSecCodeInfoIdentifier` is
     `com.agentharbor.AgentHarbor.ah-node` and `kSecCodeInfoTeamIdentifier` is Agent
     Harbor's team, both fixed at build time.

  Any failure prints which check failed and exits non-zero, before Node.js starts.
  `ElectronInitializeICUandStartNode`, the app's executable and the Helpers are
  unchanged, so with the fuse off they still never enter Node mode.

- **`ah-node`.** A small executable that calls that entry point. It sits in the app
  bundle where the framework resolves the app's bundle as it does for Electron's own
  Helper apps (AHE-M3 fixes the exact path). It is signed with the team's Developer ID,
  the hardened runtime and only `com.apple.security.cs.allow-jit` and
  `com.apple.security.cs.allow-unsigned-executable-memory`. Library validation stays on,
  so it loads only the team-signed framework.
- **Who uses it.** Every Node.js program the macOS app runs
  ([Packaging.md § macOS App Bundle Structure](Packaging.md#macos-app-bundle-structure)): the bundled
  `claude-code-acp`, the ah-lib workflows that the automatic Node.js choice runs, and
  Appium ([Computer-Use.md § Electron Node.js Runtime](Computer-Use/Computer-Use.md#electron-nodejs-runtime)).
  Until it ships (AHE-M3), the macOS app has no Node.js runtime of its own, and
  macOS releases wait for it.
- **What the gate does not stop.** Any process can still run its own Node.js; the gate
  only ensures that the app's signed identities, which the key-custody service and the
  Keychain trust, never run JavaScript they did not ship.
- **Other platforms.** The gate is macOS only. Linux and Windows run Node.js programs on
  `node` on `PATH` and keep the fuse off.

## Browsing

_Reviewed by the operator directly (no active owner of the browser automation specs)._

Today the browser automation specs use two engines: the Electron automation host for
session use, and the user's installed real Chrome for interactive login and as a
fallback when a site flags Electron
([Browser-Automation/README.md § Session Acquisition and Browser Strategy](Browser-Automation/README.md#session-acquisition-and-browser-strategy),
[Credential-Automation.md § "Login-browser engine & anti-detection"](Credential-Automation.md),
[Email-Login-Link-Forwarding.md § 4](Email-Login-Link-Forwarding.md)). With Agent
Harbor's own Electron:

- **Anti-detection (AHE-M5).** First measure: the automation host as `ah browser`
  launches it, and the installed stock Chrome as the control, on public fingerprint
  pages and on the sites the operator names. Each difference is fixed in application
  code where it can be (User-Agent client hints matching the User-Agent, the in-page
  automation tells the real-Chrome launches already remove); a difference inside the
  binaries gets a patch under AHE-AREQ3.
- **Real browser chrome (AHE-M6).** Browser sessions handed to the user show an address
  bar with the page's origin, back, forward and reload: in a top-level window when the
  user is at the machine, and in the remote view when the session is remote. This is
  application UI on Electron's `WebContentsView`; it needs a patch only if application
  code cannot provide it.
- **What changes for the real-Chrome engine.**
  - **Interactive login stays on real Chrome.** Google's refusal of sign-in in embedded
    browsers is a policy, not a fingerprint (Browser-Automation/README.md § "Rationale"),
    and presenting our Electron as Chrome to get past it is out of scope.
  - **Session use** stays on the Electron host, and the real-Chrome fallback for a site
    that flags Electron stays until AHE-M5's measurement shows our build passing that
    site's checks as stock Chrome does. Then the fallback becomes a per-site option, not
    the default.
  - **Handing a session to the user** can use our Electron with real chrome (AHE-M6)
    where today it opens real Chrome, for sessions that are not interactive logins.

## Testing

- **Build reproducibility (AHE-M1).** Two builds of the same `build.toml` produce archives
  whose framework binaries match, apart from documented nondeterminism.
- **Gate tests (AHE-M3), on macOS, against the signed app:**
  - `ah-node -e 'process.version'` prints the framework's Node.js version;
  - a copy of `ah-node` re-signed ad hoc, or with another identifier under the team, or
    with another team's certificate, exits non-zero naming the failed check, and runs
    no JavaScript;
  - `ELECTRON_RUN_AS_NODE=1` with the app's executable and with each Helper opens the
    GUI or exits, and never evaluates a script;
  - `codesign -d --entitlements :-` on `ah-node` lists exactly the two V8 entitlements;
  - claude-code-acp, an ah-lib workflow and Appium run on `ah-node` on a Mac with no
    other Node.js.
- **Browsing (AHE-M5, AHE-M6).** The measurement report, and for each fix a test that
  shows the measured difference gone, run against our build and the stock Chrome
  control.
