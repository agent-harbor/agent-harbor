# Agent Harbor Electron

<!-- cspell:words AHE ah-node SecCodeCopySelf SecCodeCheckValidity SecCodeCopySigningInformation kSecCodeInfoIdentifier kSecCodeInfoTeamIdentifier electronDist libelectron AgentHarborNodeMain SetDefaultDllDirectories QueryFullProcessImageNameW WinVerifyTrust WINTRUST OriginalFilename dladdr RUNPATH asInvoker uiAccess dumpbin readelf NoNewPrivs getAppMetrics dyn KiB wmain -->

## Overview

Agent Harbor builds its own Electron from source: the upstream release the app pins,
plus a small patch set. Every package that ships the Electron app (the macOS DMG and
fleet bundle, the Linux packages and AppImage, the Windows MSI) uses that build instead
of upstream's prebuilt archive. The build serves three goals:

1. **A gated Node.js entry point** (every platform). Only one separate executable,
   `ah-node`, can start the framework's own Node.js. It is a small executable that
   links the app's one Electron runtime, so Node.js ships once. The app's `RunAsNode` fuse stays
   off, as [Sensitive-Store-Key-Custody.md § Tier 1](Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code)
   requires, so the app and its helpers still never run as a general interpreter.
   `ah-node` is the app's only Node.js runtime: on macOS from AHE-M3, on Linux and
   Windows from AHE-M4. Releases do not wait for it ([AHE-AREQ4](#ahe-areq4-releases-do-not-wait-for-ah-node-and-our-electron-is-a-cached-build-artifact-statusapproved)):
   until then the app's Node.js programs run on `node` on `PATH`, with `RunAsNode` still
   off, on macOS until AHE-M3 and on Linux and Windows until AHE-M4.
2. **Looking like a normal browser** to sites that detect automation, where the cause
   is in the Electron or Chromium binaries rather than in application code.
3. **Real browser chrome** (address bar, back, forward, reload, the page's origin) in
   browser sessions handed to the user.

The operator decided this on 2026-12-06 (ZK, relayed by voice-mgr), after the
2026-11-25 decision of the Sensitive-Data-Sources owner to keep `RunAsNode` off, and
approved this spec and its plan the same day: _Approved 2026-12-06 by ZK (BPP AHE)._ On
2026-12-16 he replaced that decision's "macOS releases wait for AHE-M3, no interim
runtime" with [AHE-AREQ4](#ahe-areq4-releases-do-not-wait-for-ah-node-and-our-electron-is-a-cached-build-artifact-statusapproved). The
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

### AHE-AREQ2: Only `ah-node` can start the framework's Node.js `[status:approved]`

_Approved 2026-12-06 by ZK (BPP AHE)_ for macOS. The gate's design was reviewed by the
Sensitive-Data-Sources owner (subs-mgr, 2026-12-06: agreed, with the custody-refusal
test and the `NODE_OPTIONS` fuse folded in). Amended to cover Linux and Windows too
(operator, relayed by voice-mgr, 2026-12-07): _Approved 2026-12-07 by ZK (BPP AHE)._
Amended again the same day: on every platform `ah-node` is a small executable, under
100 KiB, that links the one shared Electron runtime, never a second copy of Node.js, so
on Linux and Windows the build is split into a shared library (operator's requirement,
relayed by voice-mgr, 2026-12-07), with `ah-node` specified for every platform in
[The ah-node gate](#the-ah-node-gate): _Approved 2026-12-07 by ZK (BPP ah-node shared
runtime)._ ☐ Not implemented
(AHE-M3 for macOS, AHE-M4 for Linux and Windows).

The `RunAsNode` and `EnableNodeOptionsEnvironmentVariable` fuses stay off in the shipped
app on every platform, so neither `ELECTRON_RUN_AS_NODE` nor `NODE_OPTIONS` reaches the
app or its Helpers. On every platform:

1. The framework's Node.js runs only in `ah-node`, and only after the shared runtime's
   entry point has checked that its process's own executable is `ah-node`
   ([How the gate checks the caller](#how-the-gate-checks-the-caller)).
2. `ah-node` is a small executable that links the one Electron runtime the app ships
   (the macOS framework, `libelectron.so` on Linux, `electron.dll` on Windows) and
   contains no Node.js or V8 of its own ([What ah-node is](#what-ah-node-is),
   [The shared-library split](#the-shared-library-split-linux-and-windows)).
3. `ah-node` carries no permission the key-custody service or the platform's secret
   store trusts, and the service refuses it as a peer
   ([Entitlements and permissions](#entitlements-and-permissions),
   [Key custody refuses ah-node](#key-custody-refuses-ah-node)).

Until `ah-node` ships (AHE-M3 on macOS, AHE-M4 on Linux and Windows), the app's Node.js
programs run on `node` on `PATH` with the fuses above still off (AHE-AREQ4).

_Why:_ Sensitive-Store-Key-Custody.md's Client hardening, and the Sensitive-Data-Sources
owner's conditions of 2026-11-25: the code that runs arbitrary JavaScript must not be a
binary the service trusts. One shared runtime keeps Node.js and V8 in the package once
(operator, 2026-12-07).
_Observed by:_ the tests in [Testing](#testing): `ah-node` runs JavaScript; a copy with
another identity is refused with exit status 125; the app's executable and each Helper
never evaluate a script under `ELECTRON_RUN_AS_NODE` or `NODE_OPTIONS`; the fuse wire
read from the packaged runtime; `ah-node`'s permissions; the key-custody service
refusing a connection from `ah-node`; and `ah-node` defining no V8 or Node.js code of
its own and staying under 100 KiB.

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

### AHE-AREQ4: Releases do not wait for ah-node, and our Electron is a cached build artifact `[status:approved]`

_Approved 2026-12-16 by ZK (operator decision, relayed by agent-upgrades)._ It replaces
the decision of 2026-12-06 that macOS releases wait for AHE-M3 with no interim runtime.
☐ Not implemented (AHE-M1, AHE-M2).

- **ah-node does not block releases.** `ah-node` stays required in the long term
  (AHE-AREQ2). Until AHE-M3 ships it on macOS, the macOS app's Node.js programs run on
  `node` on `PATH` with `RunAsNode` off, as on Linux and Windows until AHE-M4
  ([Packaging.md PKG-AREQ11](Packaging.md#pkg-areq11-the-app-runs-its-nodejs-programs-on-ah-node-and-never-runs-electron-as-nodejs-statusapproved)
  owns that runtime choice).
- **The build starts now, as a cached artifact.** Work on our Electron build proceeds
  at once (AHE-M1). Each build's dist archive is built once on a build executor, stored
  in the organisation's S3 store under its build identity, and recorded by SHA-256 in
  `electron/build.toml`. The release and the Nix app consume it by that hash, the way
  they consume upstream's prebuilt Electron today; no release job and no Nix build
  compiles Electron.

_Why:_ a Chromium-scale build on the release path, or a release gated on the ah-node
gate, would stall releases for long-term work.
_Observed by:_ `tests/electron_build_contract.py` (the build workflow never runs inside
`release.yml`, and each archive's SHA-256 and store key are recorded in
`electron/build.toml`); `tests/release_own_electron_contract.py` (AHE-M2: the release
jobs and `nix/macos-app.nix` fetch the recorded archive and refuse another hash).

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
- **Only landed code builds.** A run builds a revision only when it is already on
  `agents` or `dev`; any other revision is refused before the build starts. A tag or a
  dispatch can name any commit, and the executor is persistent and holds the store's
  write keys, so only reviewed code may run there.
- **Caching.** The source checkout and the build cache persist on the executor between
  builds, so a patch-only change rebuilds incrementally. Full and incremental build
  times are measured in AHE-M1 and recorded in the plan.
- **Outputs.** Each job produces the dist archive in upstream's layout
  (`electron-v<version>-<platform>-<arch>.zip`), its SHA-256 and the symbol files. They
  are stored in the organisation's S3 artifact store (the Garage bucket
  `agent-harbor-fleet`) under `electron/<upstream version>-ah.<n>/`, and
  `electron/build.toml` records the hash of each archive. Only the build job writes
  there, with a write key it receives as a secret; nothing is uploaded before that key
  exists.
- **Publishing.** Every archive is uploaded before the platform's `SHA256SUMS`, so the
  presence of `SHA256SUMS` means everything it lists is there. A build id already
  published with the same `SHA256SUMS` is left alone, and one published with other
  hashes is refused, because a published build id is immutable. Only the store's
  "not found" answer means a build id is unpublished. Any other failure to read it
  (network, authorization) stops the job, and nothing is uploaded.
- **Nix distribution.** After publishing, the build job adds the dist archive to the
  Nix store as a fixed-output path and pushes that path to the organisation's Attic
  cache. The path is the one a flat-mode fixed-output derivation with the archive's
  name and recorded SHA-256 has, and the job checks this. Nix gets the archive by
  substituting that path from Attic, so no Nix build and no Nix user needs an S3 read
  key (operator decision, 2026-12-16). A substituted path has no fetch URL a Nix user
  could rebuild it from, so the path must stay available:
  - the archives live in an Attic cache with no retention period, so Attic's garbage
    collection never removes them;
  - the S3 store remains the source of truth. Running the same step again on the
    executor (`electron/build.py cache`) fetches the archive from S3, checks it
    against the recorded SHA-256 and pushes it to Attic again, which restores a path
    the cache has lost.

### Release integration

- `release.yml` and the fleet signing job fetch the recorded archive, check its hash
  and pass the unpacked directory to electron-builder as `electronDist`; `electronVersion`
  stays the upstream version. The fuses are flipped and the app is signed and
  notarized as today.
- `nix/macos-app.nix` takes the same archive as a fixed-output path with its recorded
  hash instead of upstream's, substituted from the Attic cache (no S3 read key).
- Development keeps upstream's `electron` npm package for speed. CI's Electron tests run
  against our build once it exists, so a difference shows up before a release.
- A platform whose build is not yet available keeps upstream's prebuilt Electron, and
  its release checks say so.
- No release waits for `ah-node` (AHE-AREQ4): a release made before AHE-M3 (macOS) or
  AHE-M4 (Linux, Windows) ships our build, or upstream's where ours is not yet
  available, with the fuses off and the app's Node.js programs on `node` on `PATH`.

## The ah-node gate

_Reviewed by the Sensitive-Data-Sources owner (subs-mgr): the macOS gate on 2026-12-06,
and the Linux and Windows identity checks and the key-custody refusal on 2026-12-07
(agreed, with the Linux deployment condition below)._

This section specifies `ah-node` on every platform. The milestones cite it; they do not
add to it.

### What ah-node is

`ah-node` (`ah-node.exe` on Windows) is the app's only Node.js runtime. It is a small
executable that links the one Electron runtime the app ships, and never a second copy
of Node.js (operator, 2026-12-07):

- **Its own code is a launcher.** It contains no Node.js and no V8. It loads the shared
  Electron runtime and calls the runtime's exported entry point
  `AgentHarborNodeMain(argc, argv)`, passing its own command line unchanged, and exits
  with the status the entry point returns.
- **It stays under 100 KiB** (102,400 bytes) as shipped, on every platform:
  - macOS: each architecture slice of the Mach-O, with its code signature (Developer
    ID, hardened runtime, entitlements);
  - Windows: the whole file, with its version resource, its manifest and its
    Authenticode signature with the timestamp;
  - Linux: the file as packaged.

  Measured on 2026-12-07, a minimal launcher of this kind is 14,440 bytes on Linux x64
  (stripped, linking only the runtime library and libc) and 51,888 bytes on macOS
  arm64 (signed ad hoc with the hardened runtime, the two entitlements and its
  identifier; a Developer ID signature adds about 9 KB, as Electron's Helpers show).
  Two choices keep it there:
  - it is a minimal build target of its own, not Chromium's `executable` template:
    Electron's Helper executables come from that template and are 121,888 bytes on
    macOS arm64;
  - on Windows it links no C runtime of its own. Chromium links the C runtime
    statically, and that alone would exceed the bound. So `ah-node.exe`'s own entry
    point (no `main`, no CRT start-up) calls `AgentHarborNodeMain(0, NULL)`, and on
    Windows the runtime then reads the process's command line itself
    (`GetCommandLineW`), as Node.js's own `wmain` does. Its expected size is about 20 KB: a few
    KB of code, imports and resources, and 10 to 14 KB of Authenticode signature
    with the certificate chain and the RFC 3161 timestamp.

- **The shared runtime** holds Electron's, Chromium's, V8's and Node.js's code, once:
  - macOS: `Electron Framework.framework`, upstream's own layout;
  - Linux: `libelectron.so`, and Windows: `electron.dll`, from the shared-library split
    below.
- **The entry point** checks the calling process ([How the gate checks the
  caller](#how-the-gate-checks-the-caller)), then starts Node.js the way
  `ElectronInitializeICUandStartNode` does, without its `RunAsNode` fuse check. Any
  failed check writes `ah-node: refused: <check>: <detail>` to standard error and
  returns exit status 125 before Node.js starts.
- **Unchanged:** `ElectronInitializeICUandStartNode`, the app's executable and the
  Helpers. With the `RunAsNode` fuse off they never enter Node mode.

| Platform | `ah-node`                                                                                                                                              | Shared runtime                                     | How `ah-node` finds the runtime                                                                                                                                                                                             |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS    | a Mach-O executable in the app bundle, where the framework resolves the app's bundle as it does for Electron's own Helper apps (AHE-M3 fixes the path) | `Contents/Frameworks/Electron Framework.framework` | linked against the framework by `@rpath`, as the Helpers are                                                                                                                                                                |
| Linux    | `ah-node` beside the app's executable, in the same directory as `libelectron.so`                                                                       | `libelectron.so`                                   | `DT_NEEDED` on `libelectron.so` with `DT_RUNPATH` `$ORIGIN` only                                                                                                                                                            |
| Windows  | `ah-node.exe` beside the app's executable, in the same directory as `electron.dll`                                                                     | `electron.dll`                                     | imports `electron.dll`, loaded from the application directory; the process calls `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_APPLICATION_DIR \| LOAD_LIBRARY_SEARCH_SYSTEM32)` first, so no other directory can plant one |

### The shared-library split (Linux and Windows)

Upstream builds Electron for Linux and Windows as one executable (`electron`,
`electron.exe`). There is no library a second executable could link, so the build splits
it, as macOS already is and as Chrome is on Windows (`chrome.exe` loading `chrome.dll`):

- The patch set turns the executable's code into a shared library target
  (`libelectron.so`, `electron.dll`) that exports `ElectronMain` and
  `AgentHarborNodeMain`. The app's executable becomes a stub that calls `ElectronMain`.
  The stub keeps the app's name, icon, version resource and manifest; electron-builder
  renames it as it renames upstream's executable.
- Every process role keeps running through the stub: the browser process, and the
  renderer, GPU, utility and zygote processes that Electron starts by re-executing its
  own executable with `--type=`. The sandbox therefore starts as before; AHE-M4's tests
  check that it does.
- `ah-node` is the second executable that links the library.
- The dist archive carries the library beside the executable, so electron-builder,
  which copies the whole `electronDist` directory, ships it without a change.
- Its cost is measured in AHE-M4 and recorded in the plan: the patch's size, the time
  to rebase it onto a new Electron release, the build time, and the bytes shipped
  against upstream's single executable.

### How the gate checks the caller

On every platform the entry point checks the identity of its own process's main
executable, so that only `ah-node` can start Node.js. Each identity is fixed when the
runtime is built, and none comes from the environment or the command line.

- **macOS (code signature).**
  1. `SecCodeCopySelf` and `SecCodeCheckValidity` with default flags: the process's own
     code signature is valid.
  2. `SecCodeCopySigningInformation`: `kSecCodeInfoIdentifier` is
     `com.agentharbor.AgentHarbor.ah-node` and `kSecCodeInfoTeamIdentifier` is Agent
     Harbor's team.

  It checks itself, not another process by its PID, so it cannot be fooled by PID reuse
  or a spoofed audit token.

- **Windows (Authenticode).** There is no Developer ID; the identity is the
  Authenticode signature Agent Harbor's Windows binaries already carry
  ([Packaging.md § Code Signing](Packaging.md#code-signing)).
  1. The process's image path (`QueryFullProcessImageNameW` on its own process).
  2. `WinVerifyTrust` with `WINTRUST_ACTION_GENERIC_VERIFY_V2` on that file: the
     signature is valid, chains to a trusted root, and carries a timestamp.
  3. The signer certificate's subject `O=` is Agent Harbor's publisher, `Schelling
Point Labs Inc`, and its enhanced key usages include the durable identity EKU of
     Agent Harbor's Azure Artifact Signing account. These are the same two constants the
     Windows install script pins ([Packaging.md § Windows Install
     Script](Packaging.md#windows-install-script)). The thumbprint is not pinned,
     because Artifact Signing certificates last a few days.
  4. The image's version resource names `OriginalFilename` `ah-node.exe`. The
     Authenticode hash covers the version resource, so a signed app executable
     cannot be renamed into `ah-node`.

  Windows refuses writes to an executable image while a process runs it, so the file
  checked is the image that runs. `ah-node` ships on Windows only in signed releases:
  until Agent Harbor's signing certificate exists and its identity EKU is recorded,
  every check fails and no Windows release carries `ah-node`.

- **Linux (installed path and ownership).** Linux has no code signatures, so the gate
  checks where the executable is and who can change it:
  1. `readlink("/proc/self/exe")`: the process's executable is a file named `ah-node`.
  2. `dladdr` on the entry point gives the library's path. The executable is in the
     same directory as the loaded `libelectron.so`.
  3. If the library is owned by root (a package installation), `ah-node` and its
     directory are owned by root too and are not writable by group or others. In an
     AppImage the directory is the image's read-only mount, and only checks 1 and 2
     apply.

  On Linux the gate keeps the app's executable from ever becoming an interpreter. It is
  not what makes custody safe: a user who can change the library can remove the gate.
  The key-custody service's own peer check (below), which trusts only root-owned,
  immutable executables that it names, is what does.

  **Custody-bearing Linux deployments are the root-owned package form only.** A Linux
  installation whose app is a key-custody client is the root-owned package that the
  service's peer check trusts. An AppImage, which runs from a mount of a file the user
  owns and gets only checks 1 and 2, is outside the custody trust boundary by
  construction: the service never accepts an executable from one. A packaging change
  must not put a custody client in a user-writable layout (Sensitive-Data-Sources
  owner, 2026-12-07).

### Entitlements and permissions

- **macOS.** Signed with the team's Developer ID and the hardened runtime, with only
  `com.apple.security.cs.allow-jit` and
  `com.apple.security.cs.allow-unsigned-executable-memory`: no `keychain-access-groups`
  and no `application-groups`. Library validation stays on, so it loads only the
  team-signed framework.
- **Windows.** Signed like every Windows binary, inside electron-builder before it is
  packed ([Packaging.md § Code Signing](Packaging.md#code-signing)). Its manifest
  requests `asInvoker`, never elevation, with `uiAccess` false. It runs under the
  app's process mitigation policy, which loads only Microsoft-signed or same-signer
  DLLs (`ProcessSignaturePolicy`), so it loads only the signed `electron.dll`.
- **Linux.** In the packages, `ah-node` is mode 0755 and owned by root. It has no file
  capabilities, and no setuid or setgid bit.
- **Every platform.** The fuses live in the shared runtime, so they apply to `ah-node`
  too: `NODE_OPTIONS` is ignored (`EnableNodeOptionsEnvironmentVariable` off), and the
  inspector options (`--inspect` and its variants) are refused (the Node inspector fuse
  off). The programs that run on `ah-node` must not rely on either.

### Key custody refuses ah-node

`ah-node` runs arbitrary JavaScript, so the key-custody service never accepts it as a
peer ([Sensitive-Store-Key-Custody.md § Tier 1](Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code)):

- **macOS.** `ah-node` shares the app's team but not its designated requirement, which
  pins the identifier, so peer verification refuses it, and it carries no Keychain
  access group. This holds only while peer verification stays keyed on the designated
  requirement, not on the team alone (Sensitive-Data-Sources owner, 2026-12-06).
- **Windows and Linux.** `ah-node` is signed by the same publisher and ships in the
  same build as the app, so a valid signature or build membership alone would accept
  it. The service therefore accepts only the custody-client executables it names
  ([Sensitive-Store-Key-Custody.md § Tier 1](Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code),
  peer verification by signed binary): on Windows by the `OriginalFilename` in the
  signed version resource, never `ah-node.exe`; on Linux by the executable's name
  within the known build, never `ah-node`. Its owner made that change, approved by the
  operator on 2026-12-07 (agents `5033771d3a`). On Linux it applies to the root-owned
  package form only. An AppImage is outside the trust boundary (above).
- **Every platform.** A test connects to the service from `ah-node` and expects the
  refusal ([Testing](#testing)).

### Command line

`ah-node` takes exactly Node.js's command line
([Node.js CLI](https://nodejs.org/api/cli.html)), because the entry point passes it on
unchanged:

```
ah-node [node-options] [script.js | -e <code> | -p <code> | -] [arguments]
```

- `ah-node --version` prints the Node.js version of the pinned Electron release, as
  `node --version` does. `process.versions.electron` names the Electron version.
- Exit status: the program's own, as with `node`. 125 means the gate refused, before any
  JavaScript ran. Node.js itself does not use 125
  ([Node.js exit codes](https://nodejs.org/api/process.html#exit-codes)).
- The two options the fuses remove (`NODE_OPTIONS` and the inspector) behave as
  [Entitlements and permissions](#entitlements-and-permissions) says.
- Users do not call `ah-node` directly. The app's launchers name it: `claude-code-acp`'s
  launcher, the automatic Node.js choice and Appium
  ([Packaging.md PKG-AREQ11](Packaging.md#pkg-areq11-the-app-runs-its-nodejs-programs-on-ah-node-and-never-runs-electron-as-nodejs-statusapproved)).

### What the gate does not stop

Any process can still run its own Node.js. The gate only ensures that the app's
identities, which the key-custody service and the Keychain trust, never run JavaScript
they did not ship.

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
- **ah-node tests, on every platform, against the packaged app** (macOS in AHE-M3,
  Linux and Windows in AHE-M4; `tests/ah_node_test.py`):
  - `ah-node -e 'process.version'` prints the pinned release's Node.js version, and
    `ah-node --version` prints the same.
  - A copy with another identity exits with status 125, names the failed check, and
    runs no JavaScript:
    - macOS: re-signed ad hoc, with another identifier under the team, and with another
      team's certificate;
    - Windows: unsigned, signed by another publisher, and the signed app executable
      copied under the name `ah-node.exe` (its `OriginalFilename` differs);
    - Linux: renamed, moved to another directory, and in a package installation a copy
      the user owns.
  - `ELECTRON_RUN_AS_NODE=1`, and `NODE_OPTIONS=--require=<script>`, with the app's
    executable and with each Helper open the GUI or exit, and never evaluate the script.
    The packaged runtime's fuse wire has `RunAsNode`,
    `EnableNodeOptionsEnvironmentVariable` and the Node inspector off.
  - `ah-node` ignores `NODE_OPTIONS` and refuses `--inspect`.
  - `ah-node`'s permissions are exactly those of [Entitlements and
    permissions](#entitlements-and-permissions): `codesign -d --entitlements :-` on
    macOS; the signature, the manifest's `asInvoker` and `OriginalFilename` on Windows;
    the mode, the owner and no file capabilities on Linux.
  - `ah-node` defines no V8 or Node.js symbols of its own and resolves them from the
    shared runtime (`nm`/`otool -L` on macOS, `readelf --dyn-syms` and `DT_NEEDED` on
    Linux, `dumpbin /imports` on Windows), and it stays under 100 KiB as [What ah-node
    is](#what-ah-node-is) measures it (each macOS architecture slice with its
    signature, the Windows file with its version resource and signature).
  - The key-custody service refuses a connection from `ah-node` and accepts the app.
  - `claude-code-acp`, an ah-lib workflow and Appium run on `ah-node` on a machine with
    no other Node.js.
- **The shared-library split (AHE-M4), on Linux and Windows:** the app starts and its
  Electron smoke tests pass as on upstream's build. The renderer, GPU and utility
  processes run through the stub with the sandbox on: `app.getAppMetrics()` reports
  them `sandboxed` on Windows, and on Linux each renderer runs in its own PID namespace
  with `NoNewPrivs` set (`/proc/<pid>/status`). The dist archive holds the library
  beside the executable.
- **Browsing (AHE-M5, AHE-M6).** The measurement report, and for each fix a test that
  shows the measured difference gone, run against our build and the stock Chrome
  control.
