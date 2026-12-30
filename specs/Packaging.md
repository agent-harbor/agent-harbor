# Agent Harbor Packaging

<!-- cspell:words abuild LASTEXITCODE lsregister msiexec NAVIMATICS WDAC accesspointd dearmored espeak followerd GGML ggml gpasswd gpgcheck gpgkey HKLM Intune Kokoro lessac libclang libonnxruntime onnxruntime phonemize postupgrade preremove preun preupgrade SLES soname Zorin pullable NSPR ALSA Pango Xcomposite Xdamage Xext Xfixes Xrandr alsa MSIRESTARTMANAGERCONTROL UPGRADINGPRODUCTCODE osslsigncode csops tzdata Rekor libcudart libcublas libcublasLt libnvblas cccl libnvjpeg ctranslate cuSPARSELt cuobjdump nvdisasm ptxas NVTX NCCL torchvision rpmsign addsign rpmkeys EPEL optdepend optdepends noarch preinst autoremoved -->

## Overview

This document describes the design rationale and constraints that govern how Agent Harbor is
packaged for distribution. It captures the target packaging contract rather
than the current implementation status. The implementation path for
interruption-free package upgrades is tracked in
[Installed-Version-Activation.milestones.org](../milestones/Installed-Version-Activation.milestones.org).

Agent Harbor ships on three platforms:

| Platform | Architectures                                                                                 | Primary Format                                    | Status |
| -------- | --------------------------------------------------------------------------------------------- | ------------------------------------------------- | ------ |
| Linux    | x86_64, aarch64                                                                               | .deb, .rpm, AppImage, .pkg.tar.zst, .apk, tarball | Active |
| macOS    | arm64 only                                                                                    | .dmg (app bundle), Homebrew                       | Active |
| Windows  | x86_64, arm64 (arm64 not yet released; see [Windows Install Script](#windows-install-script)) | .msi (install script, manual, IT)                 | Active |

## Requirements

<!-- provenance: developer -->

Namespace `PKG`. PKG-REQ1 to PKG-REQ4 record the operator's decision of 2026-11-12
on public release channels. They apply to every channel in
[Public Release Channels](#public-release-channels). PKG-REQ5 records the operator's
decision of 2026-11-17 on the macOS app's Electron runtime. Later milestones cite them
by ID. PKG-REQ6 records the operator's decision of 2026-11-18 on release
metadata for user fleets. PKG-REQ7 records the operator's decision of
2026-11-21 on signing the fleet's pinned macOS app and moving it to
Electron 44. PKG-REQ8 records the operator's decision of 2026-11-21 that a
fleet Mac's deploy installs and activates the full end-user app and checks it.
PKG-REQ9 records the operator's decisions of 2026-11-22 on where the
fleet-pin signing CI lives, signing the standalone `ah` with the app, and the
Electron 44 version, and the decision of 2026-11-24 that a `fleet-sign/<sha>`
tag also starts the signing workflow; it amends PKG-REQ5 and PKG-REQ7. PKG-REQ10 records the
operator's decisions of 2026-11-20 and 2026-11-21 that Agent Harbor is one
package, carrying the CLI core and the Electron app, on every platform.
PKG-REQ11 records that the app runs its Node.js programs on `ah-node`, the gated
entry point of Agent Harbor's own Electron (operator, 2026-12-06 for macOS, 2026-12-07
for Linux and Windows), and never runs Electron as Node.js; it amends PKG-REQ5 and
PKG-REQ7. Its amendment of 2026-12-16 (operator) keeps `ah-node` as the target but
stops releases waiting for it: until AHE-M3, macOS runs these programs on `node` on
`PATH`, as Linux and Windows do until AHE-M4.

### Source

Operator, 2026-11-12: "The downloads on the agent harbor web-site is the most
important one, but all of them should be kept in sync with the latest release."

The macOS requirement ([PKG-REQ4](#pkg-req4-macos-releases-are-apple-silicon-only-and-every-channel-says-so-statusproposed))
follows from the same session's finding that releases have carried no Intel macOS
artifact since v0.4.0.

### PKG-REQ1: Every public channel serves the latest release `[status:proposed]`

At any moment, every channel in [Public Release Channels](#public-release-channels)
offers the latest released version of Agent Harbor, and a user who installs through it
gets that version.
_Why:_ the operator wants the channels "kept in sync with the latest release"; a user
should not get an older Agent Harbor because of the channel they picked. _Observed by:_
a channel probe that reports every channel at the latest tag.

### PKG-REQ2: The website download page is the primary channel and is checked first `[status:proposed]`

The website's download entry points (the site's install section and its link to the
public release downloads) are the primary channel. They carry the latest release first,
and every check of the channels starts with them.
_Why:_ the operator calls the website downloads "the most important one"; it is where a
new user starts. _Observed by:_ the channel probe listing the website first and the
release procedure naming it first.

### PKG-REQ3: A release is not complete while a public channel lags `[status:proposed]`

A release is not finished, and is not reported as finished, while any channel in
[Public Release Channels](#public-release-channels) serves an older version or cannot
be read. A lagging channel fails the release visibly and names the channel. A channel
that falls behind after a release is reported until it is current.
_Why:_ a Homebrew tap was eight months stale without anyone noticing, because the
release counted as done without it. _Observed by:_ the release workflow's final gate
(the job `public-channels-gate`) and the daily check, both described in
[Release gate and daily check](#release-gate-and-daily-check), each failing or opening
an issue on a lagging channel; the gate's workflow can be dispatched against recorded
fixtures that lag.

### PKG-REQ4: macOS releases are Apple Silicon only, and every channel says so `[status:proposed]`

Agent Harbor for macOS is released for Apple Silicon (arm64) only. Every public channel
that offers a macOS build states that it is for Apple Silicon, and none promises or
offers an Intel (`x86_64`) macOS build, or leads an Intel Mac user to a download that does
not exist.
_Why:_ the `ort` crate has had no `x86_64-apple-darwin` ONNX Runtime prebuilt since
v0.4.0, so no release since then carries an Intel macOS artifact; a channel that
implies otherwise sends users to a 404 or a broken install. _Observed by:_ a check that
no channel's macOS entry names Intel, and that each channel's Apple Silicon wording is
present.

### PKG-REQ5: The shipped macOS app runs on Electron 35 or newer, so it can run the workflows itself `[status:approved]`

✓ Implemented 2026-11-18: the app pins Electron 41.10.7 (Node.js 24.18) in
`electron-app/package.json`, which both the electron-builder DMG and
[`nix/macos-app.nix`](../nix/macos-app.nix) take (Evidence below; `ah review` on
a Mac with only this app is not yet observed, and the full Nix app build is not
verified). It reaches users with the next release.

**Amended by [PKG-REQ11](#pkg-req11-the-app-runs-its-nodejs-programs-on-ah-node-and-never-runs-electron-as-nodejs-statusapproved) (approved 2026-12-07 by ZK):**
the shipped app's Electron cannot run as Node.js. Its `RunAsNode` fuse is off
([Sensitive-Store-Key-Custody.md § Tier 1, "Client hardening"](Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code)), so Electron ignores `ELECTRON_RUN_AS_NODE`. The evidence below came from
a bundle assembled without the fuses (`scripts/assemble-macos-app.py` does not
flip them); the DMG's app never passed the probe. The workflows run on `ah-node`
instead ([Agent-Harbor-Electron.md § The ah-node gate](Agent-Harbor-Electron.md#the-ah-node-gate)), whose Node.js is the framework's own, so the Electron pin still
sets the Node.js version and its `require(esm)` support.
Operator decision of 2026-11-17, settling the choice in issue
`2026-11-13-the-installed-apps-electron-33-cannot-load-the-esm-only-sdk-so-workflows-need-a-system-node`
(resolved by this pin, and removed).

The macOS app that Agent Harbor ships (the electron-builder DMG and the Nix-built
`agent-harbor-macos-app` alike) is upgraded to Electron 35 or newer, whose Node.js
(22.14 or newer) can `require()` ES modules. The runtime probe of the automatic
Node.js choice (`process.features.require_module`, see
[macOS App Bundle Structure](#macos-app-bundle-structure)) is kept unchanged and then
passes for the app, so a Mac with only the app installed and no system Node.js runs
`ah review` and `ah exec` workflows on the app's own runtime. Explicitly rejected:
giving the ESM-only SDK packages (`@agent-harbor/sdk`, `@agent-harbor/workflow-sdk`,
`@agent-harbor/milestones-file`) a CommonJS entry point, and switching ah-lib to load
them with `import()`.
_Why:_ the bundled runtime exists so that no separate Node.js installation is needed
([Computer-Use.md § Electron Node.js Runtime](Computer-Use/Computer-Use.md#electron-nodejs-runtime)); upgrading
it meets the requirement the probe already tests, where the rejected options would
remove the need for `require(esm)` and force the probe to be relaxed in the same
change. _Observed by:_ `ELECTRON_RUN_AS_NODE=1` with the installed app's executable
printing a Node.js version of 22.14 or newer and `process.features.require_module`
true; the automatic choice selecting the app on a Mac with no `node` on `PATH`; and
`ah review` and an `ah exec` workflow completing there.

_Evidence (2026-11-18, macOS 26 on Apple Silicon):_ the bundle was assembled by
`scripts/assemble-macos-app.py` (the Nix derivation's assembly step) from the pinned
upstream archive and the `yarn build:dev` output, without the CLI payload. Its
executable, run with `ELECTRON_RUN_AS_NODE=1` and the probe script, prints
`v24.18.0 true`, where the installed app (Electron 33.4.11) prints `v20.18.3 false`. With that
installed app hidden from the process by a Seatbelt profile, no `node` on `PATH` and
the bundle in `~/Applications`, `ah exec --no-daemon` chose the bundle and ran a
script that `require()`s `ah-lib/dist/loops/review-fan-out.js`, and through it
`@agent-harbor/sdk`, on Electron 41.10.7; with the installed app visible the same
command refuses with "cannot require() an ES module", because the lookup stops at the
first location that holds the app. The `launched_sub_session_notifications` cells
pass (6 of 6) with the dev shell's Node.js. The probe and `select_adequate_runtime`
are unchanged, and their unit tests pass.
_Nix (2026-11-18, on `agents` at 66ae650c5d5 plus this change):_
`.#webui-csr-deps` builds under the repinned fixed-output hash, and `.#webui-csr`
builds offline from it. Of `.#agent-harbor-macos-app`'s inputs, the Electron
archive (`electron-v41.10.7-darwin-arm64.zip`) is fetched under its pinned hash, and
`agent-harbor-electron-app-dist` builds offline from the same cache.
☐ Not verified: the full `.#agent-harbor-macos-app` build. It was stopped while
compiling the bundled `ah` CLI (that host's free disk fell below its 35 GB floor), so
the assembled, ad-hoc-signed Nix app at this pin has not been built. This change
touches the CLI only in comments.
☐ Not yet observed: `ah review` completing with the app's runtime as the only
Node.js. A daemon-backed review cannot run under the Seatbelt profile that hides the
installed app (the CLI refuses a daemon that runs under one), so this needs a Mac
whose only app is one built at this pin.

_Why 41.10.7:_ it is the final release of the 41 line, and the Agent Harbor nixpkgs fork
carries it with the same archive hash (the flake's pinned nixpkgs carries an older
41, 41.3.0; `nix/macos-app.nix` fetches the upstream archive either way). It
includes the fix (41.10.4) by which a popup opened from a sandboxed frame inherits
the frame's sandbox flags. 42 was not taken because of two of its changes. macOS
notifications moved to `UNNotification`, which needs a code-signed app: the release
DMG is Developer ID signed and keeps them, but the Nix-built app and development
runs are ad-hoc signed, and whether an ad-hoc signature is enough was not checked.
And the `electron` package stopped downloading its binary at install time, which
the dev shell and the Playwright tests rely on. Electron supports only its three
newest majors, 43 to 45 as of this date, so 41 (and 42) no longer receive upstream
security fixes, and every supported major needs 42's work first. Moving on is
tracked in [the open issue](../issues/2026-11-18-the-app-pins-electron-41-which-upstream-no-longer-supports.org).
The operator's decision of 2026-11-21 sets the next version: Electron 44.10.2,
taken once the fleet's app is Developer ID signed, so that the signature
`UNNotification` needs is present
([PKG-REQ7](#pkg-req7-the-fleets-pinned-macos-app-is-developer-id-signed-and-notarized-in-ci-then-moves-to-electron-44-statusapproved)).
Amended 2026-11-22 by the operator
([PKG-REQ9](#pkg-req9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved)):
the target is the Agent Harbor nixpkgs fork's current Electron 44 release,
44.11.3 on 2026-11-22, not 44.10.2.
☐ Not yet moved.

### PKG-REQ6: Every release publishes the metadata a fleet needs to roll it out `[status:proposed]`

Operator, 2026-11-18 (relayed by agent-upgrades), on users' fleets with
automatic updates ([Live-Upgrades.md LU-REQ17](Live-Upgrades.md#lu-req17-a-users-fleet-with-automatic-updates-can-roll-out-in-rings)):
"Our release publishing channels need to provide any necessary metadata that
might be relevant for this."

Every release publishes, beside its artifacts, a machine-readable record of
what a fleet needs to decide whether and how to take it: its API revision
and compatibility window, its breaking changes, its urgency and its soak
hints. A user's hub reads it without credentials, and can verify that it
comes from the release. The record's format and location are in
[§ Release Metadata](#release-metadata), ☐ Proposed (agent-upgrades / pin-canary-spec, not the operator).
_Why:_ a fleet that updates automatically acts on a release before any
person reads its notes, so what the notes say about compatibility must be
data it can read. _Observed by:_ the channel probe reading the record of the
latest release, and the release gate failing a release without one.

### PKG-REQ7: The fleet's pinned macOS app is Developer ID signed and notarized in CI, then moves to Electron 44 `[status:approved]`

☐ Not implemented. No CI job builds the fleet pin's app today: it is built
from the pin on a fleet Mac when the cache is warmed by hand, and is ad-hoc
signed ([§ Nix-Built macOS App](#nix-built-macos-app)).

Amended by the operator's decisions of 2026-11-22
([PKG-REQ9](#pkg-req9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved)):
the CI job of item 1 is a workflow in this repository, dispatched or started
by a `fleet-sign/<sha>` tag (PKG-REQ9 item 2, 2026-11-24), that also
signs and notarizes the standalone `ah`, and publishes both to the fleet
store by revision; the pin records the revision and the hashes (item 3); and
item 4's Electron version is the fork's current 44.x, not 44.10.2. The text
below is the decision of 2026-11-21, with each amended point marked.

Operator decision of 2026-11-21 (relayed by the campaign manager):
"App signing (PKG): the fleet's pinned macOS app must be properly signed.
After the Nix build, the CI that builds the fleet pin signs and notarizes
Agent Harbor.app with the Developer ID, the same way the release DMG
pipeline already does, and fleet Macs install that signed copy
(home-switch's installAgentHarborApp today; the nix-darwin module of the
infra pin design later). Then move Electron to 44 (44.10.2 from the AH
nixpkgs fork) and check that notifications show in the signed fleet build."
And: "The signing key and the Apple notarization credentials belong in CI
secrets. Do not put them on any host."

It requires, in this order:

1. **Signing in CI.** For every revision that becomes the fleet pin, a CI
   job builds `agent-harbor-macos-app-release` with Nix and then runs the
   post-build Developer ID step of
   [§ Nix-Built macOS App](#nix-built-macos-app) ("Signing") over a copy
   of the output: the same identity, provisioning profiles, entitlements,
   hardened runtime, notarization and stapling as the release workflow's
   `build-macos` job applies to the electron-builder bundle
   ([§ Code Signing and Notarization](#code-signing-and-notarization)).
   The same-build CLI record is written in that step or after it, so it
   describes the signed bundle and the CLI installed beside it
   ([§ Same-build CLI](#same-build-cli)).
   _Amended 2026-11-22:_ the job is the dispatched workflow of PKG-REQ9 in
   this repository, and the same step signs the standalone `ah`.
2. **Secrets stay in CI.** The Developer ID certificate and its password,
   the provisioning profiles and the App Store Connect notarization key
   exist only as CI secrets of the job that signs. No fleet host, developer
   machine or self-hosted runner's persistent state holds them: the job
   imports them into a temporary keychain or file under the runner's
   temporary directory and removes them when it ends, as `build-macos`
   does.
3. **Fleet Macs install the signed copy.** The fleet's installer copies the
   signed, stapled bundle of the pinned revision into `/Applications`, not
   the ad-hoc Nix output: today `installAgentHarborApp` in the dotfiles'
   Home Manager configuration (`home-switch`), later the nix-darwin module
   of the infra pin design. The installer takes the bundle by a hash
   recorded with the pin, so a host installs exactly the bundle CI signed
   for that revision, and refuses one whose hash or signature does not
   verify. The same rules as now apply otherwise (a running copy is left
   alone until the next switch). _Amended 2026-11-24 by PKG-REQ8 item 13:_
   a running copy is not deleted or overwritten, but the new bundle is
   renamed into its place, `ah-background` is restarted with SIGTERM and an
   idle GUI is quit by an AppleEvent. The operator's installed `/Applications`
   copy on a development Mac is not replaced by tests of this work.
   _Amended 2026-11-22:_ the hash recorded with the pin is that of the
   signed app's zip in the fleet store, and the pin records it beside the revision and
   the standalone `ah`'s zip hash (PKG-REQ9, items 6 and 7).
4. **Then Electron 44.** Once the signed fleet build is in place, the app
   moves from Electron 41.10.7
   ([PKG-REQ5](#pkg-req5-the-shipped-macos-app-runs-on-electron-35-or-newer-so-it-can-run-the-workflows-itself-statusapproved))
   to Electron 44.10.2, the version the decision names from the Agent Harbor
   nixpkgs fork. The electron-builder DMG and the Nix app move together, from
   the one version in `electron-app/package.json`, as now. ☐ To confirm when
   it is implemented: on 2026-11-21 the fork's `agent-harbor` branch
   (`114b90db26c3`) carries `electron_44-bin` 44.11.3; it carried 44.10.2
   from `b2d0aba3299d` until `95d5fd355660` moved it to 44.11.2.
   _Amended 2026-11-22, settling the flag:_ the operator chose "Electron 44";
   44.10.2 was only the fork's version when the decision was written. The
   target is the fork's current Electron 44 release when the move is made,
   44.11.3 on 2026-11-22 (PKG-REQ9, item 9).
5. **Notifications are checked in the signed fleet build.** Electron 42 and
   later post macOS notifications through `UNNotification`, which needs a
   code-signed app (the reason PKG-REQ5 stopped at 41). On a fleet Mac
   running the signed Electron 44 build, a notification the app posts
   appears in Notification Center.

_Why:_ an ad-hoc-signed app has no stable identity. Every pin bump looks
like a new application to the Keychain and to TCC, so grants and Keychain
approvals are lost at each update
([Encrypted-Chat-History-Database.md § Keystore prompts and updates](Encrypted-Chat-History-Database.md#keystore-prompts-and-updates),
[Computer-Use.md DMI-REQ1](Computer-Use/Computer-Use.md#dmi-req1-one-grant-to-agent-harbor-makes-ah-desktop-work-from-anywhere)),
and Electron 42 and later cannot show notifications without a real
signature. Signing in CI keeps the key off every host, where any process of
the user could use it. _Observed by:_ on a fleet Mac after a pin `home-switch`,
`codesign -dvvv "/Applications/Agent Harbor.app"` naming the team's
Developer ID and the source revision of the pin
(`AgentHarborSourceRevision`), `spctl --assess --type execute` and
`xcrun stapler validate` accepting it, the app's Electron framework
(`Electron Framework.framework/Resources/Info.plist`, `CFBundleVersion`) naming
the Electron 44 release the app pins
(44.10.2 in the decision of 2026-11-21; the fork's current 44.x, 44.11.3 on
2026-11-22, after the amendment), and a notification the app posts showing
in Notification Center.

### PKG-REQ8: A fleet Mac's deploy installs the full end-user app, activates every part of it, and checks it `[status:approved]`

Decided 2026-11-21 by Zahary Karadjov (relayed by agent-upgrades); items 5
to 12 added 2026-11-23 by Zahary Karadjov (relayed by voice-mgr); item 2's
FSKit enablement corrected 2026-11-23 by Zahary Karadjov (P8-2); item 13
added 2026-11-24 by Zahary Karadjov (relayed by agent-upgrades, dotfiles#8
re-review). ☐ Not
implemented; planned as BPP-M4 in
[the Background Process Packaging plan](../milestones/2026-11-02-Background-Process-Packaging.milestones.org).

Operator, 2026-11-21, verbatim: "this is not acceptable. We need to deploy a
proper full package that resembles what end users of agent harbor get after
the installation. Ideally, it will also be signed with our production keys
... it's very important that all components are deployed, they are properly
signed and all necessary OS activation steps are executed, so each new
deployment is fully functional. It's acceptable if the regular CI procedures
use the production keys while the fast emergency lane uses developer keys for
the builds."

It extends
[PKG-REQ7](#pkg-req7-the-fleets-pinned-macos-app-is-developer-id-signed-and-notarized-in-ci-then-moves-to-electron-44-statusapproved)
and requires:

1. **The fleet install equals the end-user install.** A fleet Mac installs
   every component the DMG ships, built and signed together, including the
   FSKit extension (`Contents/Extensions/AgentHarborFSKitExtension.appex`),
   the Background Process login item
   (`Contents/Library/LoginItems/Agent Harbor Background Process.app`) and
   the privileged daemon (`ah-fs-snapshots-daemon` and its LaunchDaemon).
2. **Every OS activation step runs on each deploy, and is checked.** Each
   deploy runs every OS activation step that the end-user install or the
   app's first launch performs:
   - Launch Services registration of the installed app;
   - registration and enablement of the FSKit extension, as
     `just deploy-fskit-extension` does it: `lsregister`, a restart of
     `fskitd`, and enabling the extension with `ah system enable-extensions`,
     which writes the per-user enabled-modules setting
     (`~/Library/Group Containers/group.com.apple.fskit.settings/enabledModules.plist`)
     and reloads `fskit_agent`; the enablement is then checked with
     `pluginkit`. <!-- Corrected by P8-2, approved by Zahary Karadjov,
     2026-11-23, verbatim: "I think `ah system enable-extensions` is the
     right way." The earlier text said the extension is enabled with
     `pluginkit`, which the recipe never did. -->
   - (re)registration of the Background Process login item and of the
     privileged daemon;
   - after each step, a check that what it activated is active.

   A step that needs a one-time user consent in System Settings is named,
   and the deploy says that the consent is missing instead of silently
   skipping the step.

3. **Production keys in CI, development keys only in the emergency lane.**
   Regular CI signs with the production Developer ID keys and notarizes, as
   PKG-REQ7 requires. The manual emergency lane may sign with Apple
   Development keys. A development-signed build that claims restricted
   entitlements (the FSKit ones) launches only on a Mac whose device ID is in
   the development provisioning profile. The emergency lane therefore needs
   every fleet Mac registered in that profile, or else falls back to the last
   CI-signed app.
4. **Each deploy is checked end to end, and a failure is loud.** After a
   deploy, the host checks the installed app end to end: `codesign` and
   `spctl` accept it, the FSKit extension is listed and enabled, and the
   privileged daemon and the Background Process login item are running. A
   failed check is reported loudly, not passed over.

Additions approved by Zahary Karadjov on 2026-11-23 (relayed by voice-mgr,
`bpp-answers-2026-11-23.md`): A1 to A5 and A7 as proposed, and A6 and A8 as
he changed them. They settle what the four points above left open.

5. **The product owns activation and the check (A1).** Agent Harbor, not
   the dotfiles, implements the activation steps of item 2 and the check of
   item 4, and the bundle ships them: as commands of the bundled `ah`
   (proposed names `ah system activate-macos-app` and
   `ah system check-macos-install`, fixed with the implementation) or as one
   script under `Contents/Resources/cli/`. The dotfiles'
   `installAgentHarborApp`, and later the nix-darwin module, call them and
   do not restate them, so the end user's first launch and the fleet deploy
   share one implementation. The check is `ah system check-macos-install`
   (BPP-M4 (c), `crates/ah-macos-install-check`): it exits 1 when a
   component failed and 0 otherwise, also with warnings or pending consents,
   and writes its components as JSON
   (`agent-harbor.check-macos-install.v1`, each component as
   `{status, component, message}`, as in `deploy-check.json`) to
   `~/.local/state/agent-harbor/check-macos-install.json`, and to stdout
   with `--json`, for the deploy to merge into `deploy-check.json`.
   <!-- M4-A2 (the command name, its exit codes and its JSON report):
   Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2). -->
6. **What "loud" means (A2).** A failed check exits non-zero and prints the
   failing component on one line that starts with
   `agent-harbor: DEPLOY CHECK FAILED:`. `home-switch` finishes the rest of
   the activation first, so one broken app does not block the rest of the
   user's environment, and then exits non-zero. The failure is written to
   `~/.local/state/agent-harbor/deploy-check.json`, where fleet monitoring
   can read it.
7. **A missing consent is reported, not failed (A3).** A step that waits for
   a one-time consent in System Settings (the administrator prompt for the
   privileged daemon) is reported as `pending consent`, with where to grant
   it. The FSKit extension is not such a step: item 2 enables it with
   `ah system enable-extensions`, which needs no consent in System Settings,
   so an extension that is not enabled after that step fails the check
   under item 6. <!-- Made consistent with item 2 as corrected by P8-2,
   approved by Zahary Karadjov, 2026-11-23. --> It is not a
   failure, so an unattended deploy does not fail every time, and it stays
   in the output until the consent is granted.
8. **The emergency lane's keys (A4).** The Apple Development certificate
   and the development provisioning profiles are age files in
   `agent-harbor/infra`, in a rotation group of their own beside
   `apple-release-signing`. They are decrypted only into a temporary
   directory, for `rcodesign sign --pem-source`, and are never imported into
   a Keychain. The lane is a manual `workflow_dispatch` CI job that skips
   notarization, and the keys reach it as Actions secrets rendered from
   those age files. It is not a command run on a Mac, so PKG-REQ7 item 2,
   "no developer machine holds them", stands unchanged for development keys
   too. Confirmed by Zahary Karadjov on 2026-11-23 (relayed by voice-mgr,
   `bpp-answers-2026-11-23.md` Part 3): he approved A4 as presented to him,
   "the emergency lane's Apple Development keys are age files in
   agent-harbor/infra, never in a Keychain, used via a manual
   workflow_dispatch job".
9. **The bundled AI agents are components (A5).** "Every component the DMG
   ships" includes the agents the DMG bundles in `Contents/Resources/cli/`:
   `codex`, `codex-code-mode-host`, `codex-acp` and `claude-code-acp` with
   the `claude-code-acp-runtime/` it runs on `ah-node` ("Bundled AI agents"; on
   `node` on `PATH` until AHE-M3, PKG-REQ11 as amended 2026-12-16).
   The fleet bundle stages them as `just build-ai-agents-darwin` does for the
   DMG, signs the bundled Claude Code and `ah-node` with their own
   entitlements and runs
   `scripts/check-macos-claude-code-acp.sh` on the signed app. This is A5's option (a), not its option (b), an exception that the
   fleet gets them from `ah-agents`; confirmed by Zahary Karadjov on
   2026-11-23 (relayed by voice-mgr, `bpp-answers-2026-11-23.md` Part 3):
   "the fleet bundle includes the bundled AI agents, as the DMG does". The
   ad-hoc Nix app keeps leaving them out for Nix hosts, which
   install them from `ah-agents`
   ([§ Nix-Built macOS App](#nix-built-macos-app)); the fleet installs the
   signed bundle, not that app.
   <!-- K1-A3 (the fleet bundle includes the claude-code-acp runtime, signs
   the bundled Claude Code with its own entitlements and runs the
   claude-code-acp check): Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2). -->
10. **The fleet build is stored on the organisation's S3 store (A6, as
    changed).** Operator, 2026-11-23, verbatim: "I think we have an S3-like
    service on [the storage host]. It can store the fleet builds." The
    CI-signed bundle and a `SHA256SUMS` file go to the organisation's S3
    artifact store (its host is named in the operator's dotfiles):
    Garage, served at `https://s3.metacraft-labs.com/`, defined in
    `metacraft-labs/infra` `services/s3-artifact-store/` through the
    `mcl-s3-artifact-store` module of `metacraft-labs/nixos-modules`.
    <!-- No fleet host named in this item (the operator's rule of
    2026-11-30): _Approved 2026-12-04 by ZK (BPP 2026-12-04 item 5)._ -->
    - The endpoint answers only from the NetBird overlay and the fleet LAN,
      and every request needs a SigV4 key; anonymous reads are refused. The
      signing workflow's runner and the fleet Macs reach it over NetBird.
    - Its only bucket, `ci-artifacts`, expires objects after one day, and
      its keys serve every repository's CI. The fleet builds go to a bucket
      of their own, `agent-harbor-fleet`, added to that module's `buckets`
      list in `metacraft-labs/infra` with `lifecycleExpiryDays = 7`.
      Operator, 2026-11-23, verbatim: "I think the fleet builds should
      expire. …"
    - Keys are minted on the host with
      `mcl-garage-issue-key <name> <read|write|owner> <bucket>`, each scoped
      to one bucket: a write key for the signing workflow, a read key for
      fleet Macs.
    - Both keys reach their consumers only through age/agenix: the
      workflow's key as an age file in `agent-harbor/infra`'s GitHub
      governance root (`bootstrap/github/agent-harbor-governance-prod/`),
      rendered into this repository's Actions secrets, as
      `ATTIC_PULL_TOKEN.age`, also minted on the store's host, is today; the
      read key as an agenix secret on each fleet Mac. The store's own
      `configure-github-repo.sh` sets a key directly in GitHub and is not
      used for these.
    - The deploy fetches the bundle in its activation step, not in the
      home-manager build, and only when the fixed-output store path for the
      pinned SHA-256 is absent. It reads the read key from its agenix
      secret, refuses a file whose SHA-256 differs from the pin, and adds
      the file with `nix-store --add-fixed sha256`, keeping it as a
      garbage-collection root. A bundle the store no longer holds fails the
      check under item 6 and names the re-sign command. The installed app is
      left as it is.

    Decided 2026-11-23 by Zahary Karadjov: the organisation's S3 store only, with expiry.
    PKG-REQ9 item 7 is amended to match. The lifetime (seven days) and this
    item's text were approved 2026-11-23 by Zahary Karadjov (relayed by
    voice-mgr, `bpp-fleet-storage-expiry-question.md`, L and T2).

11. **The hand-held Developer ID copy is removed (A7).** m3's hand-made
    build of 2026-08-27 was signed with the Developer ID, so that identity
    was in some Mac's Keychain. Once the production signing set is under
    age, that copy is found and removed, as PKG-REQ7 item 2 requires. Where
    it is was not known on 2026-11-23.
12. **Profile expiry warns loudly from 30 days out, and fails only once
    expired (A8, as changed).** Operator, 2026-11-23, verbatim: "Can we
    create a very loud warning instead of failing the job somehow when the
    profile is about to expire?" From 30 days before a provisioning profile
    used for a fleet build expires (its `ExpirationDate`), three places warn,
    and none of them fails for that reason:
    - the signing workflow writes a `::warning::` annotation for each such
      profile and a section at the top of its job summary, naming the
      profile, its expiry date and the days left;
    - the post-deploy check prints a line that starts with
      `agent-harbor: DEPLOY CHECK WARNING:` with the same facts and records
      it in `deploy-check.json`;
    - fleet monitoring alerts: the check writes the expiry as a metric to
      the node-exporter textfile directory of the fleet Mac
      (`/private/var/lib/prometheus-node-exporter/textfile`, where
      `metacraft-labs/infra`'s Darwin collectors write theirs) as the gauge
      `agent_harbor_provisioning_profile_expiry_timestamp_seconds{app,profile,path}`
      (Unix time) in `agent_harbor_provisioning_profiles.prom`, and an alert
      rule in `metacraft-labs/infra` `services/monitoring/rules/`, with its
      rule test under `services/monitoring/rule-tests/`, warns from 30 days
      before the expiry.

    Once a profile has expired, the workflow refuses to sign with it and the
    check fails under item 6.

    <!-- M4-A2 (the metric's name,
    agent_harbor_provisioning_profile_expiry_timestamp_seconds, and its
    textfile): Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2). -->

13. **A deploy restarts the running app gracefully (operator decision
    2026-11-24, relayed by agent-upgrades, dotfiles#8 re-review).** The
    operator chose a graceful restart over a deploy that fails until someone
    quits the app by hand. A SIGTERM restart of `ah-background` and an
    AppleEvent quit of a GUI with no live sessions are not force-quits in the
    sense of [§ Packaged Component Upgrade Stance](#packaged-component-upgrade-stance);
    a SIGKILL, or a quit of a GUI with live sessions, still is. The deploy:
    - unpacks and verifies the new bundle into a staging directory outside
      `/Applications`, on the same volume. While the GUI runs with live
      sessions, the bundle stays staged and is not swapped in: the deploy
      reports `pending restart` with the exact step, which is not a failure,
      leaves `ah-background` and the standalone `ah` at the running
      version, and the next activation tries again. Electron starts the
      GUI's helpers from the bundle path it was launched from, so renaming
      the bundle under a running GUI can break its next window or renderer
      (operator decision 2026-11-24 (graceful restart), refined by
      agent-upgrades' third review of dotfiles#8: renaming the bundle under
      a GUI with live sessions breaks Electron helpers launched later from
      the launch-time path; this narrowing approved 2026-11-24 by Zahary
      Karadjov, relayed by voice-mgr);
    - when the GUI is idle, or not running, quits it first (below), waits
      for it to exit and only then renames the verified bundle into
      `/Applications`, with the old bundle renamed aside
      (`.Agent Harbor.app.old`) in the same volume, which does not disturb
      the processes still running from it. The old bundle is deleted only
      once no process has a file of it open, never under running Electron
      helpers;
    - restarts `ah-background` with SIGTERM through launchd
      (`gui/<uid>/com.agent-harbor.background`) and checks that the new
      process runs the new bundle's build. It never sends SIGKILL, so it
      waits for the SIGTERM to take effect and then starts the job
      (`launchctl kill SIGTERM`, then `launchctl kickstart`), rather than
      using `launchctl kickstart -k`, whose stop launchd may escalate to
      SIGKILL after the job's exit timeout (launchd.plist(5) `ExitTimeOut`);
      an instance that does not exit is left running and fails the deploy
      under item 6. The app in `/Applications` is then already the new
      version while the standalone `ah` stays at the previous one, until an
      activation restarts `ah-background`;
    - quits the GUI only by an AppleEvent quit by its bundle ID
      (`com.agentharbor.AgentHarbor`), and only when it has no live
      sessions: the per-user daemon is not running, or it lists none that is
      queued, provisioning, running, pausing, resuming or stopping. A GUI
      with live sessions, whose sessions cannot be listed, or that does not
      quit, is left running and the new bundle stays staged, as above;
    - moves the standalone `ah`'s `current` link only after `ah-background`
      has restarted from the new bundle, so the CLI does not move ahead of
      the app.

    The product follow-up, in which `ah-background` notices that its
    bundle's revision changed and relaunches itself when idle, is BPP-M4
    deliverable (j).

    How `ah-background` relaunches itself (BPP-M4 (j)). _Approved 2026-12-04 by ZK (BPP 2026-12-04 item 2)._ The operator's decision says what
    (notice the replaced bundle, relaunch when idle through launchd, never
    SIGKILL, keep B4 and B5); these are the rules the implementation
    (`crates/ah-background/src/self_relaunch.rs`) settles where the decision
    is silent:
    - At start it records its executable's path and file identity (device and
      inode), the enclosing `Agent Harbor.app` and that bundle's
      `AgentHarborSourceRevision`. Every 30 seconds it looks again. The bundle
      counts as replaced when the revision differs, or another file, or none,
      is at the launch path. An `Info.plist` it cannot read, or one without
      the key (a DMG build), changes nothing, and then only the executable's
      identity counts. The bundle it watches is the one it was launched from,
      which is `/Applications/Agent Harbor.app` on an installed Mac.
    - It is busy while the launcher window is open, while a voice capture is
      being recorded, processed or sent (always-on listening for the leader
      phrase is not busy, or it would hold the old bundle for as long as it
      is on), while a shortcut action runs, and for 60 seconds after any use
      of the tray icon, its menu or a shortcut.
    - It relaunches only when launchd's own job
      (`gui/<uid>/com.agent-harbor.background`) runs this very process from
      its launch path; otherwise starting the job would not start the new
      bundle. An instance the GUI or a terminal started, or a job that names
      another program, keeps running and says why once. The new version then
      runs from its next start, as before. Nothing executable at the launch
      path is the same: there is nothing to relaunch.
    - The relaunch is a detached helper, `/bin/sh` in its own process group
      (outside the job's group, which launchd cleans up when the job exits).
      It probes the old pid with `kill -0`, never signals it, and runs
      `launchctl kickstart` (not `-k`) once the pid is gone, or gives up after
      60 seconds without starting anything. The instance then quits its event
      loop and exits with code 0, which releases the instance lock, so the
      new instance takes the lock (B4, B5) and two never run at once.
    - The relaunch is not on Linux or Windows: there is no app bundle there
      for it to follow.

_Why:_ the operator requires each new deployment to be fully functional. The
app the fleet's `home-switch` installed on 2026-11-21 is the ad-hoc-signed
`agent-harbor-macos-app-release`, which has no FSKit extension
([§ Nix-Built macOS App](#nix-built-macos-app)): m4 and m1 had no extension in
the bundle and none registered, and m3 kept FSKit only through a Developer ID
build installed by hand.
_Observed by:_ the end-to-end check of item 4, run after each deploy on each
fleet Mac.

### PKG-REQ9: A dispatched workflow in this repository signs a pinned revision's app and standalone `ah` and publishes them to the fleet store `[status:approved]`

☐ Approved; implemented, not yet run. BPP-M4 (a) of
[the Background Process Packaging plan](../milestones/2026-11-02-Background-Process-Packaging.milestones.org)
built the workflow, its step helpers
([`scripts/fleet_sign_macos.py`](../scripts/fleet_sign_macos.py),
[`scripts/fleet-store.sh`](../scripts/fleet-store.sh)) and their contract
([`tests/macos_fleet_signing_contract_test.py`](../tests/macos_fleet_signing_contract_test.py));
no run has been started, and the fleet store's write key of item 3 does
not exist yet. Decided 2026-11-22
by the operator (relayed by the campaign manager). Its fleet store (items 3,
7 and 8) was approved 2026-11-23 by Zahary Karadjov (relayed by voice-mgr,
`bpp-fleet-storage-expiry-question.md`, T1), verbatim: "L: 7 days in the
dedicated `agent-harbor-fleet` bucket. H: as planned. T1 (the PKG-REQ9 text)
and T2 (PKG-REQ8 item 10) as drafted." It amends
[PKG-REQ7](#pkg-req7-the-fleets-pinned-macos-app-is-developer-id-signed-and-notarized-in-ci-then-moves-to-electron-44-statusapproved)
(where its CI job lives, what it signs, which Electron 44) and
[PKG-REQ5](#pkg-req5-the-shipped-macos-app-runs-on-electron-35-or-newer-so-it-can-run-the-workflows-itself-statusapproved)
(the next Electron version). Item 2's tag trigger and its `fleet-sign/<sha>`
namespace were decided 2026-11-24 by Zahary Karadjov (relayed by
agent-upgrades, `bpp-m4-dispatch-blocker-question.md`), verbatim: "D1 (b),
D2 (b)". D1 (b): a pushed tag `fleet-sign/<sha>` also starts the workflow,
because GitHub dispatches only a workflow whose file is on the default branch
(`stable`), which this one reaches only by two promotions, while a tag push
runs the workflow file of the tagged commit. D2 (b): the workflow's
`upload-actions-artifact` input stays, off by default, until the fleet
store's keys are minted, and is then removed.

The operator's decisions of 2026-11-22, as relayed:

- **Where signing CI lives.** Fleet-pin signing CI lives in
  `agent-harbor/agent-harbor`. A new workflow there signs and notarizes any
  pinned revision with the repository's existing secrets; nothing is copied
  elsewhere. It publishes the signed zip to R2 (the fleet store since
  2026-11-23, item 7) under a per-revision key, and
  the pin repository records only the revision and that zip's hash. "Specify
  the key layout in Packaging.md with the workflow."
- **The standalone `ah`.** The same CI step also signs and notarizes the
  standalone `ah` with the team identity, and fleet Macs install that signed
  copy next to the app. The daemon's same-build/team rule stays as strict as
  it is.
- **Electron.** Use the Agent Harbor nixpkgs fork's current 44.x, not
  44.10.2. The operator chose "Electron 44"; 44.10.2 was only the fork's
  version when the decision of 2026-11-21 was written.

It requires:

1. **Location.** The workflow is
   `.github/workflows/fleet-pin-sign-macos.yml` in this repository (the file
   name is this specification's choice). It reads the repository secrets
   that the release workflow's `build-macos` job already uses, under the same
   names. No secret is copied to another repository (the pin repository, the
   infra repository, the dotfiles), to a GitHub environment, or to a host,
   as PKG-REQ7 item 2 requires. It also reads the fleet store's write key
   (item 3), which is not a signing secret.
2. **Trigger.** _Amended 2026-11-24 (D1 (b), Zahary Karadjov):_ a run is
   started by a `workflow_dispatch` or by pushing a `fleet-sign/<sha>` tag,
   and by nothing else (no branch push, no other tag). Both name the
   revision to sign, its full 40-hex commit SHA, and both obey the same
   revision rules:
   - _Dispatch._ The one required input, `revision`, is the SHA. GitHub
     accepts a dispatch only while the workflow file is on the default
     branch (`stable`). The workflow file and its steps come from the ref
     the run is dispatched on.
   - _Tag._ Pushing the tag `refs/tags/fleet-sign/<sha>` starts a run.
     The tag's commit is the revision signed, and `<sha>` must equal it,
     spelled in full as 40 lowercase hex digits. A tag whose name is not its
     own commit's SHA (a short SHA, another commit, a suffix) is refused.
     GitHub reads a tag-triggered workflow from the tagged commit, so the
     workflow file and its steps come from the revision itself, and nothing
     has to be on `stable`.
   - _Revision rules._ The first step refuses a branch name, tag or
     abbreviated SHA, because the fleet store key and the pin both name the
     exact commit; only a SHA that passed this check reaches the job's
     environment. The job then refuses, before it reads the fleet store or
     prepares any credential, a revision that is not on `agents`: it fetches
     `agents` from this repository and requires the revision to be its tip
     or an ancestor (`git merge-base --is-ancestor`). Both refusals fail the
     run with an error naming the rule. Any commit of `agents` may be
     signed, so signing does not wait for a release.
   - _Who may start a run._ Pushing a tag and dispatching a workflow both
     need write access to this repository, so the same people may do
     either. GitHub enforces it with the repository's permissions, which
     `agent-harbor/infra`'s GitHub governance (`terraform/github/agent-harbor-governance-prod`)
     manages. No ruleset restricts the `fleet-sign/` namespace further: on
     2026-11-24 the repository has no tag ruleset, and a ruleset could not
     tell an agent from the operator because both push as the same user. A
     malformed or moved tag signs nothing, because of the refusals above.
     A tag stays after its run. To sign a revision again once the fleet
     store has expired its set (item 7), the tag is deleted and pushed
     again, or the run is dispatched.

   Everything that goes into the bundle comes from the revision: the Nix
   build, the entitlements files and the provisioning-profile layout. Runs
   for one revision are serialized, also a dispatch with a tag (a
   `concurrency` group keyed on `fleet-sign/<revision>` for both). The
   runner is the label set `build-macos` uses
   (`[self-hosted, nix-darwin, aarch64-darwin]`). The dispatch input
   `upload-actions-artifact` (off by default) also keeps a run's zips and
   `SHA256SUMS` as a seven-day Actions artifact. It exists only until the
   fleet store's keys are minted and is then removed (D2 (b), 2026-11-24). A
   tag run has no inputs and never keeps one.

3. **Secrets, by name and use.** Each is imported into a file or temporary
   keychain under `$RUNNER_TEMP` and removed at the end of the job, also on
   failure, as `build-macos`'s "Clean Up Credentials" step does:
   - `PROD_MACOS_CERTIFICATE`, `PROD_MACOS_CERTIFICATE_PWD`: the Developer ID
     Application `.p12` and its password, converted to the PEM that
     `rcodesign sign --pem-source` reads.
   - `PROD_MACOS_SIGNING_IDENTITY`: the identity the imported certificate
     must carry. `build-macos` takes the identity from the certificate and
     does not read this secret. This workflow refuses to sign when the two
     differ.
   - `APPLE_TEAM_ID`: the team that every signed Mach-O file and bundle must
     name. After signing, the job checks the `TeamIdentifier` that
     `codesign -dv` prints for each one.
   - `PROVISION_PROFILE_APP`, `PROVISION_PROFILE_EXTENSION`: the host app's
     profile, embedded at `Contents/embedded.provisionprofile`, and the FSKit
     extension's profile. `build-macos` skips a missing profile. Here a
     missing profile fails the run, because a fleet app without the FSKit
     extension fails PKG-REQ8 item 1.
   - `NOTARY_API_KEY`, `NOTARY_API_KEY_ID`, `NOTARY_API_ISSUER_ID`: the App
     Store Connect API key used to submit both zips to Apple's notary
     service.
   - `FLEET_S3_ACCESS_KEY_ID`, `FLEET_S3_SECRET_ACCESS_KEY`: a write key
     scoped to the `agent-harbor-fleet` bucket (PKG-REQ8 item 10), minted with
     `mcl-garage-issue-key agent-harbor-fleet-sign write agent-harbor-fleet`
     and rendered into this repository's Actions secrets from age files in
     `agent-harbor/infra`.
4. **Build.** At `revision`, the job builds
   `packages.aarch64-darwin.agent-harbor-macos-app-release` with Nix, with
   the FSKit extension built on the runner and passed through its
   `fskitExtension` override ([§ Nix-Built macOS App](#nix-built-macos-app)).
   It also builds `packages.aarch64-darwin.ah-release`, the standalone CLI of
   the same release channel and revision, which the app's derivation already
   takes as its `ah-binary`.
5. **Signing, `ah` first, then the app.**
   - _The standalone `ah`._ The job copies the `ah-release` output out of the
     store into a relocatable directory, `ah-<rev12>-arm64/`, holding `bin/`
     (the real executable `.ah-wrapped`, `llm-api-proxy`, `ah-command-relay`)
     and `lib/`. The `bin/ah` wrapper is rewritten, as `just sign-macos-cli`
     rewrites it, to `exec` the copy's `bin/.ah-wrapped`. Its default
     `AH_SANDBOX_TOOLS_DIR` is changed from the store path to the signed app's
     `Contents/Resources/sandbox-tools`, which is of the same revision, and
     its interpreter from the store's bash to `/bin/bash`, so that the
     wrapper names no store path either. A wrapper of any other shape is
     refused. <!-- M4-A3 (the wrapper's interpreter `/bin/bash`):
     Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2). --> The
     non-system dylibs go into `lib/` through
     [`scripts/bundle-macos-dylib-closure.sh`](../scripts/bundle-macos-dylib-closure.sh),
     as for the app's `Contents/Resources/cli/`. No load command may name
     `/nix/store`: the hardened runtime's library validation loads only
     libraries signed by the same team, so an ad-hoc-signed store dylib would
     not load. The job signs every Mach-O file in the directory inside out
     with the Developer ID: `rcodesign sign --for-notarization` (hardened
     runtime and a secure timestamp), identifier `com.agentharbor.<name>`
     for each executable (`com.agentharbor.ah` for `.ah-wrapped`). These are the fixed identifiers
     `just sign-macos-cli` uses, so the Keychain's designated requirement
     stays the same across pins
     ([Remote-LLM-Proxy-Trust.md § Signing the fleet's `ah`](Remote-LLM-Proxy-Trust.md#signing-the-fleets-ah-follow-up-of-operator-decision-1)).
   - _The same-build CLI record._ The job then computes the cdhash of the
     signed `bin/.ah-wrapped` and writes the app's
     `Contents/Resources/cli/same-build-cli`. Its `executable=` is the path
     at which item 8 installs that file, and its `cdhash=` is the cdhash of
     the signed file. A secure timestamp and notarization leave the code
     directory, and therefore the cdhash, unchanged. The record therefore
     describes the bytes the fleet runs.
   - _The app._ The four steps of "Signing" in
     [§ Nix-Built macOS App](#nix-built-macos-app) run over a writable copy of
     the store output. The record above is written before step 3 seals the
     bundle's resources.
6. **Notarization and packaging.** Each zip is made with
   `ditto -c -k --keepParent`, which keeps the frameworks' symlinks and the
   extended attributes, and is then notarized:
   - `AgentHarbor-<rev12>-arm64.zip` holds `Agent Harbor.app`. The job
     submits a zip of the signed app, waits for acceptance, staples the
     ticket to the app (`xcrun stapler staple`), and zips the stapled app
     again. The published zip holds the stapled app.
   - `ah-<rev12>-arm64.zip` holds `ah-<rev12>-arm64/`. It is submitted as is
     and published as notarized. A bare Mach-O file cannot carry a stapled
     ticket. Gatekeeper looks the ticket up online when it assesses one of
     these files, and the fleet's installer gives none of them the quarantine
     attribute.

   Before upload, the job checks the outputs as PKG-REQ7's observation does:
   `codesign --verify --deep --strict`, `spctl --assess --type execute` and
   `xcrun stapler validate` accept the app; `AgentHarborSourceRevision`
   equals `revision`; every Mach-O file carries `APPLE_TEAM_ID`; and the
   record's `cdhash=` equals the `CDHash=` of the signed `bin/.ah-wrapped`.

7. **Fleet store key layout.** The job writes to the
   `agent-harbor-fleet` bucket of the organisation's Garage store at
   `https://s3.metacraft-labs.com/` (PKG-REQ8 item 10):

   ```text
   macos/<revision>/AgentHarbor-<rev12>-arm64.zip
   macos/<revision>/ah-<rev12>-arm64.zip
   macos/<revision>/SHA256SUMS
   ```

   `<revision>` is the full 40-hex SHA. `<rev12>` is its first 12 hex
   digits. `SHA256SUMS` is `shasum -a 256` output for the two zips. The
   reasons:
   - The release keys `macos/v<version>/` by version, but every commit
     between two releases has the same Cargo version, so a version cannot
     name a pinned revision. The full SHA can, and it is what the pin
     records, so the URL follows from the pin without a lookup.
   - The file names follow the release's `AgentHarbor-<version>-arm64.dmg`,
     with the short revision in place of the version, so a downloaded zip
     still names its revision. `arm64` is the only macOS architecture
     (PKG-REQ4).
   - Objects expire seven days after upload (the bucket's lifecycle; fleet
     builds expire, operator 2026-11-23). The job uploads the two zips first
     and `SHA256SUMS` last. A run for a revision whose three objects are all
     present signs nothing: it re-verifies the zips against `SHA256SUMS`,
     reports their hashes and succeeds. A run for a revision whose set is
     absent or incomplete signs again and publishes new zips and a new
     `SHA256SUMS`. Signing again produces different bytes (new timestamps and
     notarization tickets), so its summary says that the hashes changed and
     that the pin must be re-recorded.

8. **Pin record and fleet install.** The pin repository records the
   revision and the SHA-256 of each published zip, and nothing else. The URLs
   follow from item 7. For example, with field names left to the pin
   repository's specification:

   ```toml
   revision = "<40 hex>"
   app_zip_sha256 = "<64 hex>"
   ah_zip_sha256 = "<64 hex>"
   ```

   The run's summary prints these three values, so whoever moves the pin
   copies them from the run. A fleet Mac's deploy (today
   `installAgentHarborApp` of `home-switch`, later the infra pin design's
   nix-darwin module) downloads both zips from the fleet store with the read
   key of PKG-REQ8 item 10; a zip the store no longer holds fails the deploy
   check (PKG-REQ8 item 6) and names the re-sign command. It refuses either one whose
   SHA-256 differs from the pin, and checks the signatures of item 6. It
   then installs the app at `/Applications/Agent Harbor.app` (PKG-REQ7
   item 3, PKG-REQ8) and the standalone `ah` beside it at
   `/Library/Application Support/Agent Harbor/fleet-cli/<revision>/`, a
   root-owned path that does not depend on the user, as the record's
   `executable=` requires. A `current` link in that directory points at the
   installed revision. The fleet's `PATH`, and the `ah` of its LaunchAgent
   (`services.agent-harbor.launchAgentAh` under nix-darwin), use `current`.
   An earlier revision's directory stays until no process runs from it. On
   fleet Macs this replaces running `just sign-macos-cli` after each pin
   bump. That step stays the way to sign `ah` on a developer Mac.

9. **Electron 44 from the fork.** When the app moves off Electron 41.10.7
   (PKG-REQ7 item 4), `electron-app/package.json` pins the exact Electron
   44 release that the Agent Harbor nixpkgs fork's `agent-harbor` branch
   carries at that time. On 2026-11-22 that is 44.11.3: `electron_44-bin`
   and the source-built `electron_44` at the branch head `114b90db26c3`,
   moved there by `453930852c75`. The `aarch64-darwin` archive hash must be
   the same in both places, as it was for 41.10.7. 44.10.2 is not the
   target. The "to confirm" flag of PKG-REQ7 item 4 is settled.
10. **The daemon's rule stays as it is.** The bundled daemon of the signed
    app is team-signed, so it requires peers of its team and ignores the
    same-build record
    ([Sensitive-Data-Sources.md § Daemon authentication as implemented (SDS5)](Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5)).
    The CI-signed standalone `ah` carries the same team, so the daemon admits
    it under that unchanged rule. The other direction works too: a daemon
    that is the signed standalone `ah` (a nix-darwin LaunchAgent) admits the
    app's bundled CLI by team. Neither the rule nor the record format
    changes. The record is still written (item 5), so the bundle never
    carries a record that describes bytes other than the ones the fleet
    runs.

_Why:_ the release workflow already holds every credential that signing
needs, so a workflow beside it signs pinned revisions without new secrets
and without moving any. Keying the published files by revision lets a pin
name exactly one signed build. Signing the standalone `ah` in the same step
gives it the team identity that the daemon's unchanged rule and the
Keychain's team partition require, so the fleet needs neither a per-Mac
signing step nor an exception in the daemon.
_Observed by:_ a run (tagged or dispatched) for a pinned revision that leaves the three
keys of item 7 in the fleet store and prints the hashes; a second run for that revision
that signs nothing and prints the same hashes; on a fleet Mac after the pin
deploy, the checks of PKG-REQ7 and PKG-REQ8 item 4, `codesign -dvvv` on
`/Library/Application Support/Agent Harbor/fleet-cli/current/bin/.ah-wrapped` naming
`APPLE_TEAM_ID`, and `ah credentials status` from that `ah` succeeding
against the app's bundled daemon.

This decision overrides, for the fleet pin, the alternative that
[Remote-LLM-Proxy-Trust.md § Signing the fleet's `ah`](Remote-LLM-Proxy-Trust.md#signing-the-fleets-ah-follow-up-of-operator-decision-1)
rejected, "A CI job publishing a Developer ID-signed `ah`"; that section
says so.

### PKG-REQ10: Agent Harbor is one package, and a name and version identify one file `[status:approved]`

☐ Approved, not implemented (BPP-M2p). Approved by Zahary Karadjov,
2026-11-21 (bpp-answers-2026-11-21d.md), amended: agent-harbor-cli removed at
once. The Windows package is the MSI alone (MSI1 (b)); that change to this
approved text was approved by Zahary Karadjov on 2026-11-25 as part of UPD3
(bpp-answers-2026-11-25.md Part 8, on bpp-windows-updater-question.md §5.5).

On every platform the Agent Harbor package carries the CLI core and the Electron app
together: `agent-harbor` on Linux (`.deb`, `.rpm`, Arch, `.apk`), `Agent Harbor.app` (DMG
and Homebrew cask) on macOS, and the MSI on Windows. No channel
publishes a CLI-only Agent Harbor package: the CLI-only `agent-harbor-cli` Linux package
and the CLI-only Homebrew formula are retired, not built and not published. The CLI-only
artifacts that remain are not packages: the portable and musl-static tarballs, the
macOS CLI tarball the Nix package repackages, and the server role images
([§ Server role images](#server-role-images)). Server-role images are not end-user
channels and are not counted by PKG-REQ1. Every repository channel (4 to 7) and every
release carries at most one package file per format, package name, version and
architecture.
_Why:_ the operator, 2026-11-20: "GUI components are necessary for the browser automation
features of the core CLI. Thus, I think we should have a single package that combines the
GUI and the CLI core", and 2026-11-21: "We should end with a single agent harbor package
that combines both the core CLI and the Electron app on all platforms" and "since
agent-harbor-cli has no users, it can be removed right away". Also, v0.6.17's YUM
repository served two `agent-harbor` 0.6.17-1 x86*64 packages.
\_Observed by:* `scripts/check-repo-package-names.py` in `build-and-upload-repos`;
`scripts/check_nfpm_packages.py` (the Electron app is in `agent-harbor`, no path has two
owners); the channel probe reading the repository indexes and the tap (no
`agent-harbor-cli`, no formula).

<!-- Amended by MSI1 (b), Approved by Zahary Karadjov, 2026-11-25
(bpp-answers-2026-11-25.md, Part 6): "the MSI and NSIS installers on Windows"
became "the MSI"; Windows ships one installer. -->

<!-- Amended by SI14 and SI14b, Approved by Zahary Karadjov, 2026-11-28
(bpp-answers-2026-11-29-si.md): the server role images joined the list of
CLI-only artifacts that are not packages, and the sentence "Server-role images
are not end-user channels and are not counted by PKG-REQ1." was added, on the
operator's ruling, bpp-answers-2026-11-29-si.md SI14. -->

### PKG-REQ11: The app runs its Node.js programs on `ah-node` and never runs Electron as Node.js `[status:approved]`

_Approved 2026-12-07 by ZK (BPP AHE)_ (proposed 2026-12-06 for macOS, widened to
Linux and Windows 2026-12-07). ☐ Not implemented (BPP-M5 with AHE-M3 for macOS, AHE-M4
for Linux and Windows).

The Electron app runs its Node.js programs on `ah-node`, the gated entry point of
Agent Harbor's own Electron ([Agent-Harbor-Electron.md § The ah-node gate](Agent-Harbor-Electron.md#the-ah-node-gate)): the
bundled `claude-code-acp` adapter, the ah-lib workflows that the automatic
Node.js choice runs for `ah review`, `ah exec` and `ah ask`, and Appium
([Computer-Use.md § Electron Node.js Runtime](Computer-Use/Computer-Use.md#electron-nodejs-runtime)).
It never runs its Electron executable or a Helper as Node.js, and its `RunAsNode`
and `EnableNodeOptionsEnvironmentVariable` fuses stay off on every platform.

- **macOS** (the DMG and the fleet bundle), from AHE-M3. The app ships no other
  Node.js runtime. Until AHE-M3 these programs run on `node` on `PATH`, as on Linux
  and Windows (the amendment of 2026-12-16 below); releases do not wait for
  `ah-node`.
- **Linux and Windows** (the Linux packages, the AppImage and the MSI), from AHE-M4
  (operator, 2026-12-07). Until then these programs run on `node` on `PATH`: the
  Linux packages depend on `nodejs`, and on Windows Node.js is a system dependency.
  _Why:_ the Client hardening of Sensitive-Store-Key-Custody.md requires `RunAsNode`
  off, and the Sensitive-Data-Sources owner kept it off on 2026-11-25: with it on, any
  same-user process could run arbitrary code as the Developer-ID-signed app and read
  the store's keys. `ah-node` runs the framework's own Node.js under its own identity,
  which the key-custody service does not accept, so nothing is bundled twice
  (Agent-Harbor-Electron.md, AHE-REQ2).
  _Observed by:_ `scripts/check-macos-claude-code-acp.sh` on the signed app (the fuses
  off, `ah-node`'s identifier and entitlements, and the adapter running on it); the
  automatic Node.js choice selecting `ah-node` on a Mac with no `node` on `PATH`; from
  AHE-M4, the same on the installed Linux package and Windows MSI.

**Amended 2026-12-16 by the operator (interim until AHE-M3):** `ah-node` is still the
target (AHE-M3 for macOS, AHE-M4 for Linux and Windows), but no release waits for it;
this reverses the 2026-12-06 decision that macOS releases wait for AHE-M3 with no
interim runtime (Agent-Harbor-Electron.md records the same in AHE-REQ4). Until AHE-M3, on macOS the bundled `claude-code-acp` launcher, the
ah-lib workflows of the automatic Node.js choice and Appium run on `node` on `PATH`,
exactly as on Linux and Windows until AHE-M4. With no `node` on `PATH` each of them
fails with a message that names the fix: install Node.js 22.12 or newer and put it
on `PATH` (the loop driver's `require()` of an ES module needs it; see
[§ macOS App Bundle Structure](#macos-app-bundle-structure), "Bundled AI agents"). The `RunAsNode` and
`EnableNodeOptionsEnvironmentVariable` fuses stay off; nothing runs the app's
Electron or a Helper as Node.js, and the automatic Node.js choice does not offer the
installed app's Electron, whose probe would start the GUI. A `node` from `PATH` is
not a key-custody peer: it is refused by the per-connection peer verification of
[Sensitive-Store-Key-Custody.md § Tier 1](Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code),
so this adds no custody exposure (its owner, 2026-12-16), on one condition: the
macOS app never hands one of these children (`claude-code-acp`, the ah-lib driver,
Appium) a pre-authenticated custody connection and never proxies custody access to
them under the app's own identity. Making any of them a custody client needs its own
Sensitive-Store-Key-Custody treatment; running it on `node` from `PATH` does not
make it one. _Observed by, until AHE-M3:_ `scripts/check-macos-claude-code-acp.sh` on the signed app finds
`RunAsNode` off (it fails if the fuse is on, so the fuse cannot quietly come back),
runs the adapter on the `node` of the caller's `PATH`, and finds that the launcher
with no `node` on `PATH` exits 127 naming the fix; `ah-node`'s identifier and
entitlements are checked from AHE-M3.

## Public Release Channels

Every public channel, how a release reaches it, and how its version is read without
credentials. The channel probe implements the "Version read from" column. The order is
the order of checking ([PKG-REQ2](#pkg-req2-the-website-download-page-is-the-primary-channel-and-is-checked-first-statusproposed)).
`<ver>` is the version without the `v` prefix. The channel numbers are identifiers
that the probe, the issues and the milestones cite, so they are stable: number 2 is
no longer a row of this table (see
[Not a public channel](#not-a-public-channel-the-github-release-repository)) and is
not reused.

| #   | Channel                                                                    | URL                                                                                                                                | Published by                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Version read from                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| --- | -------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Website (marketing site, Next.js static export in `apps/agent-harbor.com`) | `https://get.agent-harbor.com`                                                                                                     | `.github/workflows/deploy-sites.yml`: a push to branch `live-marketing-website` runs `wrangler pages deploy` (manual promotion of `dev`; not part of `release.yml`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | The page renders no version number. Its download entries are the install one-liner (`installCommand`) and the macOS and Linux download links (`macosDmgUrl`, `linuxPortableUrl`, `apps/agent-harbor.com/app/lib/constants.ts`), which are `latest` aliases on channel 3, so the site never names a version. Read the link targets: each alias must be the released file (compared with the versioned file as channel 3 is). A link to a GitHub `releases/latest` page, if the site ever has one, is read as a redirect to the tag.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| 3   | Direct downloads (Cloudflare R2)                                           | `https://downloads.agent-harbor.com`                                                                                               | `release.yml` publish job: `scripts/upload-macos-cloudflare.sh` and `scripts/upload-linux-portable-cloudflare.sh` (the tarballs with their signed `SHA256SUMS`, [§ Linux portable tarball authentication](#linux-portable-tarball-authentication)), and `scripts/upload-windows-cloudflare.sh` (the signed MSIs and their `SHA256SUMS`; `windows/latest/SHA256SUMS` last and never moved to an older version, because the install script and the [Windows updater](#windows-updates) both read it). With `republish_tag`, the same script re-uploads the tag's Windows files from its GitHub release under the same rule. A dry run uploads to `_staging/<run id>/` and never to the published paths | Versioned paths exist (HTTP 200 on HEAD): `macos/v<ver>/ah-macos-arm64.tar.gz`, `macos/v<ver>/AgentHarbor-<ver>-arm64.dmg`, `linux/v<ver>/agent-harbor-portable-<ver>-x86_64-linux.tar.gz`. Aliases `macos/latest/ah-macos-arm64.tar.gz`, `macos/latest/AgentHarbor-latest-arm64.dmg` and `linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz` carry no version, so compare their `content-length` and checksum with the versioned file. `linux/v<ver>/SHA256SUMS` and `linux/v<ver>/SHA256SUMS.asc` exist, the signature verifies against the release key (`agent-harbor-archive-keyring.asc` at the APT and YUM roots), and every tarball's digest matches its line; `linux/latest/SHA256SUMS` and `linux/latest/SHA256SUMS.asc` are byte-identical to them. `windows/v<ver>/AgentHarbor-<ver>-x64.msi` and `windows/v<ver>/SHA256SUMS` (HTTP 200 on HEAD); `windows/v<ver>/AgentHarbor-<ver>-arm64.msi` once arm64 is released. `windows/latest/SHA256SUMS` names the versioned files, so its file names give the version, and its hashes must equal those of `windows/v<ver>/SHA256SUMS`. It is served with `Cache-Control: no-cache`, and every file it names answers 200 on HEAD at `windows/v<ver>/`: it is what the install script and the [Windows updater](#windows-updates) read. There is no `latest.json` and directory URLs answer 404. |
| 4   | APT                                                                        | `https://apt.agent-harbor.com`                                                                                                     | `release.yml` job `build-and-upload-repos` (`scripts/check-repo-package-versions.sh`, `scripts/generate-repo-index.sh`, `scripts/upload-repo-cloudflare.sh`); the same job republishes an existing release from the release's package files when the workflow is dispatched with `republish_tag`                                                                                                                                                                                                                                                                                                                                                                                                     | `dists/stable/Release` and `dists/stable/main/binary-amd64/Packages`: the `Version:` of each package (`0:<ver>-1` for `agent-harbor-ai-tools`). `binary-arm64/Packages` exists and is empty.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| 5   | YUM                                                                        | `https://yum.agent-harbor.com`                                                                                                     | same job                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `repodata/repomd.xml`, which names `repodata/<hash>-primary.xml.zst`; read each package's `<version ver= rel=>`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| 6   | Arch (pacman)                                                              | `https://arch.agent-harbor.com` (root answers 404)                                                                                 | same job (`scripts/build-arch-repo.sh`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `x86_64/agent-harbor.db`, the file pacman fetches (the same content as `agent-harbor.db.tar.gz`), a tar of `<pkg>-<epoch>:<ver>-<rel>/desc` entries. `aarch64/agent-harbor.db.tar.gz` answers 404.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| 7   | Alpine (apk)                                                               | `https://apk.agent-harbor.com` (root answers 404)                                                                                  | same job (`scripts/build-alpine-repo.sh`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `v3.19/main/x86_64/APKINDEX.tar.gz`, whose `P:` and `V:` lines give `<pkg>` and `<ver>-r<rel>`. `v3.19/main/aarch64/APKINDEX.tar.gz` answers 404.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| 8   | Homebrew tap: cask `agent-harbor`                                          | `https://github.com/agent-harbor/homebrew-tap` (`brew install --cask agent-harbor/tap/agent-harbor`)                               | `release.yml` job `stage-homebrew-tap-release-assets` (`scripts/stage-homebrew-tap-release-assets.sh`) stages the tarballs and cask on a `release-assets/*` branch; the tap's `publish-release-assets.yml` publishes the release and updates the cask; the CLI-only formula is retired (PKG-REQ10)                                                                                                                                                                                                                                                                                                                                                                                                   | The tap's latest release tag, and `version` in `Casks/agent-harbor.rb`. `Formula/agent-harbor.rb` is absent.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| 9   | Install script                                                             | `https://install.agent-harbor.com` (also `/install.sh`); Windows: `https://install.agent-harbor.com/windows` (also `/install.ps1`) | `.github/workflows/release.yml` job `generate-install-script` bundles `install/` (`scripts/bundle-install-script.sh`) and uploads the bundle as an artifact; job `deploy-install-script` deploys it to the Cloudflare Pages project `agent-harbor-install` (`--branch=main`) only after every repository the script points at serves the keys it checks ([§ Publishing the install script](#publishing-the-install-script)): a successful release is what changes the live script. `nix-ci.yml` job `build-install-script` deploys a per-branch build (`--branch=<ref>`) to the same project; it is not what serves the domain                                                                       | The script embeds no version. On macOS it requests `macos/latest/AgentHarbor-latest-arm64.dmg` (or `macos/v<ver>/...` with `--version`), and on an Intel Mac it stops with a message before any download; the native path installs from channels 4 to 7; on NixOS it prints the configuration of channel 10's module and installs nothing. The probe checks that the defaults resolve to the latest version. On Windows it reads `windows/latest/SHA256SUMS` (or `windows/v<ver>/SHA256SUMS` with `-Version`) on channel 3 and installs the MSI it names. The probe also checks that `/windows` serves the PowerShell script (not the POSIX bundle), as `text/plain; charset=utf-8`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| 10  | nixpkgs fork package `agent-harbor`                                        | `https://github.com/agent-harbor/nixpkgs`, branch `agent-harbor`, `pkgs/by-name/ag/agent-harbor/package.nix`                       | `release.yml` job `nixpkgs-package-bump` (reusable `nixpkgs-package-bump.yml`, `scripts/publish-nixpkgs-package-bump.sh`): after `publish`, a pull request into branch `agent-harbor`, merged by the job                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `version` in `package.nix`. Its URLs point at channel 3 (`linux/v<ver>/...x86_64-linux.tar.gz` and `macos/v<ver>/ah-macos-arm64.tar.gz`). Supports `x86_64-linux` and `aarch64-darwin` only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |

Not in the table, and outside [PKG-REQ1](#pkg-req1-every-public-channel-serves-the-latest-release-statusproposed)
until this spec adds it: the Nix flake of the product repository. The Docker image
`ghcr.io/agent-harbor/agent-harbor` is discontinued
([§ Discontinued: the Docker image](#discontinued-the-docker-image)).
The server role images are not a public release channel and are outside
PKG-REQ1 ([§ Server role images](#server-role-images)).

### Linux portable tarball authentication

☐ Not implemented: [the portable tarballs are published without a signed digest](../issues/2026-12-04-linux-portable-tarballs-are-published-without-a-signed-sha256sums.org).

Each release publishes `SHA256SUMS` for its portable tarballs and `SHA256SUMS.asc`, a
detached signature with the release GPG key (one of `packaging/keys/`, served as
`agent-harbor-archive-keyring.asc` at the APT and YUM roots). A client verifies the signature, then the tarball's digest, before
unpacking. `latest/` carries the same two files as the version it points to, so its
`SHA256SUMS` names the versioned tarballs (`agent-harbor-portable-<ver>-<arch>-linux.tar.gz`):
the file names give the version, and a `latest` alias is checked against the line of its
architecture. The upload
writes the tarballs first, then the versioned `SHA256SUMS` and `SHA256SUMS.asc`, and the
`latest/` copies last, so a reader of `latest/` never sees a digest list for tarballs that
are not there yet. HTTPS and the bucket's access control are transport, not authentication:
a tarball is trusted only through the signature.

### Not a public channel: the GitHub release repository

<!-- provenance: developer -->

The GitHub release repository `agent-harbor/agent-harbor-public` (formerly channel 2;
`https://github.com/agent-harbor/agent-harbor-public/releases/latest`) is **not a
public channel while the repository is internal**. Its visibility is `internal`, and
an anonymous `releases/latest` answers HTTP 404 (verified 2026-11-13), so nobody
without an account in the organisation can read or install from it.
[PKG-REQ1](#pkg-req1-every-public-channel-serves-the-latest-release-statusproposed)
to [PKG-REQ4](#pkg-req4-macos-releases-are-apple-silicon-only-and-every-channel-says-so-statusproposed)
speak of public channels, so they do not apply to it until it is readable without an
account. It becomes a public channel, and returns to the table, if the repository is
made public. Making it public is a human decision, recorded in
`issues/2026-11-13-the-github-release-repository-is-internal-so-channel-2-and-the-windows-installers-have-no-anonymous-source.org`;
this specification does not make it.

- _Published by:_ the `release.yml` publish job, step "Upload release to public
  repository" (`PUBLIC_RELEASE_REPO`, default `agent-harbor/agent-harbor-public`). The
  release carries the Windows installers, the DMG and the distro package files.
- _Version read from:_ the tag that `releases/latest` redirects to (readable with
  credentials only while the repository is internal).
- _Probe:_ the channel probe still reports the row, as `github-release-repo`, second
  in its output, with status `INFO`. `INFO` is informational: it never fails the
  probe. If the repository is made public its page is readable anonymously, and the
  probe then holds the row to the standard of a public channel (`OK`, or `LAGS` when
  it serves another version).
- _Windows:_ the signed Windows MSIs are published on channel 3
  (`downloads.agent-harbor.com/windows/`), with their `SHA256SUMS`, which is the
  anonymous source the [Windows Install Script](#windows-install-script) installs
  from (operator decision of 2026-11-21, Zahary Karadjov, WQ1 (A)). The MSIs
  stay in the internal GitHub releases as well. No NSIS installer is built
  (MSI1 (b), 2026-11-25). Making this repository public is
  a separate decision and is not made here. **No signing certificate exists yet**
  (2026-11-21), so no release is signed, none is published on channel 3, and until one
  is, no release can be installed through the Windows install script
  ([Code Signing](#code-signing)).

### Channel probe

`scripts/check-public-channels.sh [<version>]` implements the "Version read from"
column and prints one line per channel in the order above, plus, second, the
informational row of the GitHub release repository
([Not a public channel](#not-a-public-channel-the-github-release-repository)):
`<channel> | <version found> | <source URL> | <status>`. It reads every channel
anonymously, exits non-zero when any public channel is not current, and its default
`<version>` is the highest `vX.Y.Z` tag of the product repository (read with the
caller's git access, never from a channel, so a lagging channel cannot redefine
"latest"). Status is `OK`, `LAGS` (another version, or the expected one is
missing), `UNREADABLE` (not readable anonymously: a 404 counts), `RETIRED` (the
channel still serves a package
[PKG-REQ10](#pkg-req10-agent-harbor-is-one-package-and-a-name-and-version-identify-one-file-statusapproved)
retired: a repository that carries `agent-harbor-cli`, or the tap's CLI-only
formula; it is not current), `MACOS`
([PKG-REQ4](#pkg-req4-macos-releases-are-apple-silicon-only-and-every-channel-says-so-statusproposed)
is violated) or `INFO` (informational, used only by the row of the GitHub release
repository while it is not readable anonymously; `INFO` never affects the exit
status and is not counted as a channel). A row with several findings reports the
worst, in the order `UNREADABLE`, `LAGS`, `RETIRED`, `MACOS`, `OK`, and names each
in its detail. Where the table is silent the probe decides as follows:

- A package repository (channels 4 to 7) counts each package at its highest
  version, because that is what a package manager installs, and reports `LAGS`
  when any package, not only `agent-harbor`, is not at the expected version, and
  `RETIRED` while it still carries `agent-harbor-cli` (PKG-REQ10). The version it
  reports is `agent-harbor`'s; `agent-harbor-cli` is reported whatever its version
  and takes no part in the version comparison.
- A `latest` alias on `downloads.agent-harbor.com` is current when its `etag`
  (else its `content-length`) equals that of the versioned file.
- The Homebrew tap is reported as two lines: the latest release and the cask. A
  formula `agent-harbor` in the tap is reported as a third line, `RETIRED`
  (PKG-REQ10); once `Formula/agent-harbor.rb` answers 404 there is no line for it,
  and a formula that cannot be read for another reason is `UNREADABLE`. The install
  script is current when its default macOS DMG alias is current.

<!-- M2P-A1 (BPP-M2p: the `RETIRED` status, its rank between `LAGS` and
`MACOS` and that it is not current; the formula line only while the formula
exists; a repository's version is `agent-harbor`'s): Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2). -->

- The website is read through its download links: the `latest` aliases on
  `downloads.agent-harbor.com` (each is checked as channel 3 checks its alias,
  against the versioned file) and any GitHub `releases/latest` link (followed to
  its tag). It is `UNREADABLE` while a link answers 404 anonymously or the page
  has no download link, `LAGS` while an alias is not the released file, and
  `MACOS` while its page names Intel, links an Intel macOS file, or does not say
  Apple Silicon in its text (a link target such as `...-arm64.dmg` is not
  wording).

### Observed state (2026-11-13)

What was true on 2026-11-13, after v0.6.17 was republished through the repositories and
the Homebrew tap, from anonymous requests to the live URLs (`scripts/check-public-channels.sh 0.6.17`).
The contract above is the target; this list is replaced as the findings change.

- Release v0.6.17 (2026-11-08) is the latest tag. The website (channel 1), the downloads
  host (channel 3), APT, YUM, Arch and APK (channels 4 to 7), the tap's release, formula
  and cask (channel 8) all serve `0.6.17`.
- The website at `get.agent-harbor.com` links the anonymous `latest` aliases on
  `downloads.agent-harbor.com` (the macOS Apple Silicon DMG and the Linux portable
  archive) and says "Apple Silicon only" for macOS. It has no download page of its own;
  `agent-harbor.com` is the hosted WebUI.
- APT and YUM carry `agent-harbor` only at `0.6.17`. The stale `1.0` packages are gone:
  the `1.0` `.deb` answers 404.
- The Homebrew cask is in the tap (`Casks/agent-harbor.rb`, `0.6.17`, Apple Silicon only).
- **The install script still sends an Intel Mac to an `x86_64` DMG that does not exist**
  (the probe reports `MACOS`). The fix is in the repository and goes live with the next
  release, v0.6.18 (decision 2026-11-13: postponed from v0.6.17).
- The nixpkgs fork package (channel 10) was at `0.6.16` until it was bumped by hand to `0.6.17` (pull request agent-harbor/nixpkgs#7); from the next release the `nixpkgs-package-bump` job does it. It builds on `x86_64-linux`, and that `ah` reports version `0.6.17` with the published tarball's own `-dev` channel marker (tracked in `issues/2026-11-13-the-published-linux-portable-ah-reports-version-dev-and-channel-dev-instead-of-the-release-version-and-channel.org`).
- The GitHub release repository `agent-harbor/agent-harbor-public` is internal: its
  `releases/latest` answers 404 anonymously and there is no anonymous Windows download
  (informational row; making it public is a human decision).
- The Arch and Alpine repositories have only `x86_64` indexes and are unsigned; the
  public key files that the documentation points at
  (`arch.agent-harbor.com/gpg-key.asc`, `apk.agent-harbor.com/keys/agent-harbor.rsa.pub`)
  answer 404.
- The website is published by promotion to `live-marketing-website`, outside the
  release workflow, so a release can finish while the website lags.

### What a release requires

Approved by policy 2026-12-26: a release requires the build and install tests of every target
platform to pass. The rule is not yet met in full: Windows arm64 is best effort, a variable can
leave out Linux arm64, and macOS has no install test.

`release.yml` starts to publish only after every required platform has been built and
verified. Publishing means the GitHub releases with the direct downloads, the Linux
package repositories, the Homebrew tap and the install script. If a job named below as
required fails, is cancelled or is skipped, none of them changes. A run that was
cancelled starts no further publishing job, even if every required job had succeeded.

| Platform               | In a release                                                       | Built and verified by                                                                                                                                                                                                                 |
| ---------------------- | ------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Linux x86_64           | Required                                                           | `build-linux` and `build-electron-linux-x64`; `verify-linux-packages` installs the `.deb` and the `.rpm` in containers and starts the app from each; `verify-electron-linux` checks the AppImage without starting it                  |
| macOS on Apple Silicon | Required                                                           | `build-macos`, which also checks what it signed                                                                                                                                                                                       |
| Windows x86_64         | Required                                                           | `build-windows-x64`, which also checks its installers                                                                                                                                                                                 |
| Linux arm64            | Required, unless the variable `RELEASE_SKIP_LINUX_ARM64` is `true` | `build-portable-linux-aarch64`, which also checks its tarball, and `build-electron-linux-arm64`. With the variable set, both are skipped and the release goes out without them. A failed job is never accepted, whatever the variable |
| Windows arm64          | Best effort                                                        | `build-windows-arm64`. The release goes out whether it succeeds or not                                                                                                                                                                |

The install script's own build (`generate-install-script`) and the scan for internal
host names (`release-fleet-names-gate`) are required as well.

Apart from the two arm64 rows and the first limit below, a release for some platforms
only is therefore not possible, and no variable or input of `release.yml` allows one.
The last was the Linux-only exception decided on 2026-12-05 for v0.6.18 and carried over
to v0.6.19, because v0.6.18 was never released.

Limits:

- Unsigned Windows installers are never published on channel 3.
- `build-and-upload-repos` installs from the repositories it has built before it uploads
  them, the only install test of the Arch and Alpine packages. In a release, the other
  channels wait for this job, so a failed install publishes nothing. After it, `publish`
  checks the Windows signatures and the file sizes again. If it fails, or an upload
  breaks off, the channels can stay at different versions. The release gate below reports
  it.
- `republish_tag` publishes files of an existing release again and builds nothing.
- `publish-release.yml`, the manual publisher, stops if an expected file is missing,
  but does not look at the verify jobs of the runs it takes the files from. Whoever
  starts it checks them. Its input `allow_missing_arm64` leaves out missing arm64 files.

_Why:_ a user should get the same version from every channel, and never a package whose
installation check failed. _Observed by:_ `tests/release_publish_order_contract.py`,
which evaluates the conditions in `release.yml` for every required job that failed, was
cancelled or was skipped, and for a cancelled run.

### Release gate and daily check

Two checks enforce [PKG-REQ3](#pkg-req3-a-release-is-not-complete-while-a-public-channel-lags-statusproposed)
with the [channel probe](#channel-probe). Both treat the same statuses as failures,
through one piece of code (`scripts/lib/public-channels-report.sh`): every status
except `OK` and `INFO` fails, including a status the probe may add later.

Before it uploads the Linux repositories, `build-and-upload-repos` installs from each one it
built, in a container of that distribution: `agent-harbor` from each of them. The Alpine
check does not start the GUI ([System Dependencies](#system-dependencies)). It then runs `ah --version` and `oq --version`, and
checks that `/usr/bin/ah` and `/usr/bin/oq` belong to the installed package
(`scripts/lib/verify-installed-cli.sh`). A failure stops the release before anything is
published. The Homebrew tap waits for this job, in a republish too, and does not move
unless the job succeeded (`tests/release_publish_order_contract.py`). Approved 2026-12-11, ☐ not implemented: these installs check signatures in every format, the Arch and
Alpine ones included ([Signed Arch and Alpine repositories](#signed-arch-and-alpine-repositories)).

- **The release gate.** The last job of `release.yml`, `public-channels-gate`, calls
  the reusable workflow `public-channels-gate.yml` with the release tag (or, for a
  `republish_tag` run, that tag). It runs `scripts/wait-for-public-channels.sh`,
  which runs the probe up to 25 times, 60 seconds apart (both are inputs of the
  script), and stops at the first run in which every channel is current, because a
  CDN, an R2 bucket or a package index can take minutes to serve a file that was
  just published. If a channel is still not current after the last run, the job
  fails, names each such channel with its status line (as `::error` annotations and
  in the final line), and so the release run fails; the wait is about 25 to 30
  minutes at most; a wall-clock budget (40 minutes, `GATE_MAX_SECONDS`) stops the
  retries before the job's own `timeout-minutes` (45) could cancel it, so the failure
  still names the channel. A
  probe that cannot run (a usage error) fails at once without retries.
- **Position and scope.** The gate waits for every job that publishes a channel
  (`publish`, the package repositories, the Homebrew staging and the install script)
  and for nothing else, and no job waits for the gate; the
  nixpkgs bump (`nixpkgs-package-bump`) is one of them. It runs after a failed
  or skipped publishing job, because a channel that job left behind must fail the
  release and be named, but it does not run when the run was cancelled
  (`!cancelled()`, not `always()`): the gate never revives or prolongs a cancelled
  run, holds no concurrency group, and cannot be the reason a release is cancelled.
  It is skipped for a dry run, and it runs for `republish_tag`, where it checks the
  channels the republish refreshed; the republish still creates no tag and no
  release, and the gate has read-only permissions.
- **Dry run on a lagging fixture.** The gate workflow also has a manual trigger
  with a `fixtures_dir` input, which makes the probe read recorded responses
  (`tests/fixtures/public-channels`) instead of the network. Only that trigger has
  the input: `release.yml` cannot be told to use fixtures.
- **The daily check.** `public-channels-daily.yml` runs every day and on request. It
  takes the highest `vX.Y.Z` tag, runs the same probe loop (three runs one minute
  apart, so a normal release is not reported as lagging while an index settles) and
  calls `scripts/sync-public-channels-issue.sh`, which keeps one issue (label
  `public-channels-lag`) in agent-harbor/agent-harbor: it opens the issue while a
  channel is not current, listing each such channel with its status line and its
  source URL; it edits the issue and adds a comment when the set of lagging channels
  or the tag changes, and does nothing while the state is identical; and it closes
  the issue when every channel is current. It needs `issues: write` only. A channel
  that is not current for a known reason (the install script until the first release
  with the Apple Silicon fix) keeps the issue open, correctly, until that reason is gone.

- **The nixpkgs bump.** Channel 10 is the package expression in the public fork
  `agent-harbor/nixpkgs` (branch `agent-harbor`). After `publish` has uploaded the
  tarballs to `downloads.agent-harbor.com`, the job `nixpkgs-package-bump` calls the
  reusable workflow `nixpkgs-package-bump.yml` with the tag. `scripts/publish-nixpkgs-package-bump.sh`
  downloads the `x86_64-linux` portable tarball and the `aarch64-darwin`
  `ah-macos-arm64` tarball as published, checks they are whole gzip files, computes
  their SRI sha256 (never a hash taken from build output), and edits only `version` and the
  two `hash` lines through `scripts/bump-nixpkgs-package.sh`, which fails when the
  expression does not have the expected shape and refuses to move the package to an
  older version. It then commits the file to a branch `bump/agent-harbor-<version>`
  through the GitHub API (no clone of the fork), opens a pull request into `agent-harbor`,
  waits for the pull request's checks, and merges it with a rebase merge: the
  pull request is one commit, titled `agent-harbor: <old> -> <new>`, and the fork's
  `agent-harbor` branch must stay a linear series, because its channel sync stops at a
  merge commit. The fork's
  `agent-harbor` branch requires no check, but the fork's own workflows run a few jobs on
  a pull request (a skipped job counts as done), so the job waits for the checks that
  appear, merges when they are all done and green, and stops without merging, leaving
  the pull request open, when one fails or they do not finish in 25 minutes. It waits
  up to two minutes for a first check to appear and merges if none does. It also stops
  without merging when `agent-harbor` moved in the meantime. NixOS and Nix
  users follow the fork's channel branches (`<channel>-agent-harbor`, one for each active
  channel in the `channels.json` of the fork's default branch), which only the fork's
  workflow `sync-channels.yml` moves. So after the merge the job starts that workflow with a
  `repository_dispatch` event of the type `agent-harbor-bump` and waits until every channel
  branch serves the bumped version and hashes. It fails when the sync fails, naming the
  failed run, or when a channel branch does not serve them within 25 minutes. For a version
  that `agent-harbor` already serves the job opens no pull request, but it still checks the
  channel branches, starts a sync only when one of them is behind, and reports
  `already <version>` when all serve it. That makes the job safe to re-run, and a re-run is
  the repair for a failed sync.
  The job runs for `republish_tag` as well: the bump needs only published files and is the
  way to repair a failed bump, and it creates no tag and no release in this repository.
  A dispatch of `nixpkgs-package-bump.yml` with an already-served version exercises the
  downloads, the token and the channel check without a release.
- **Token for the nixpkgs bump.** The job's own token stays read-only. It writes to the
  fork with an installation token of the CI Token Provider GitHub App that the release
  workflow already uses for the public release repository, limited to the repository
  `agent-harbor/nixpkgs` and to `contents: write` (create the branch, commit, merge, send
  the event that starts the channel sync) and `pull_requests: write` (open the pull request). The App's installation already
  covers the fork with both permissions, so nothing about it changes. A bump branch name
  must not end in `-agent-harbor`: the fork's branch rules forbid creating, updating and
  deleting branches that match `*-agent-harbor`.

### Causes and repository fixes (2026-11-13)

The causes behind the state first measured on 2026-11-12, as found in the release
workflow runs and the code, and the fix for each. A channel changes only when the fix is
published (a release or a republish of v0.6.17 with `republish_tag`); each item says
whether that has happened.

- **APT and YUM, stale `1.0`.** `NixOS/bundlers` names its packages
  `agent-harbor_1.0_amd64.deb` and `agent-harbor-1.0-1.x86_64.rpm` (placeholder
  version `1.0`; `agent-harbor-fs` likewise). `scripts/collect-linux-artifacts.sh`
  copied them into `dist/` beside the lightweight packages of the same names, the
  `linux-repo-packages` artifact took every `dist/*.deb` and `dist/*.rpm`, and
  `rclone sync` made the buckets match. Fixed: the bundler outputs are renamed
  `<package>-nix...`, the repository artifact excludes them, and
  `scripts/check-repo-package-versions.sh` fails the repository job on any package
  file that is not the release version, before a repository is built. Published
  2026-11-13 by the v0.6.17 republish; the stale files are gone.
- **Website.** The links pointed at the internal repository. Fixed: they are the
  anonymous `latest` aliases on channel 3, the text says Apple Silicon, and the
  Windows installer claim is gone (see the next item). Live on
  2026-11-13.
- **Windows installers and the release repository.** The Windows installers and the
  distro package files exist only in the GitHub releases of
  `agent-harbor/agent-harbor` and `agent-harbor/agent-harbor-public`, both
  `internal`, so the repository is not a public channel
  ([Not a public channel](#not-a-public-channel-the-github-release-repository); the
  probe reports it as informational), there is currently no anonymous Windows
  download, and the website cannot offer one until that repository is made public or
  the installers are also published on channel 3. That is a human decision.
- **Homebrew cask.** The staging script required an x86_64 DMG hash. Fixed: it stages
  an Apple Silicon cask from the arm64 DMG and fails without one. The tap's
  `publish-release-assets.yml` also copied only the formula to `main`; the tap now
  installs the staged cask too (a change in `agent-harbor/homebrew-tap`). Live on
  2026-11-13.
- **Install script.** Fixed in the repository, not yet live (it goes live with
  v0.6.18): an Intel Mac gets one message and a non-zero exit before any
  download or Nix step; Apple Silicon under Rosetta 2 is still Apple Silicon.

## Release Metadata

Serves PKG-REQ6. ☐ Proposed (agent-upgrades / pin-canary-spec, not the operator).

**Where.** Each release publishes `release.json` on the direct-downloads
channel (3), at `https://downloads.agent-harbor.com/releases/v<ver>/release.json`,
with a detached signature `release.json.sig`, and the same files as assets of
the GitHub release. `https://downloads.agent-harbor.com/releases/index.json`
lists every release with its `release.json` URL, newest first, and is
rewritten by each release. The package-manager channels (4 to 8, 10) cannot
carry the record, so a hub reads it from channel 3 whatever channel its hosts
install from, and then checks that the version is available on each host's
own channel before that host's ring is promoted (PKG-REQ1 makes it so).

**Signature.** The record is signed with the release signing key whose
public half ships in every build, so a hub verifies a record with the key of
the build it runs; a record that fails verification is ignored and reported.

**Contents** (`schema: 1`; readers ignore fields they do not know, and a
field is never removed or changes meaning within a schema):

```json
{
  "schema": 1,
  "version": "0.7.0",
  "publishedAt": "2026-12-01T10:00:00Z",
  "prerelease": false,
  "api": {
    "revision": 31,
    "window": { "minReleaseRevision": 24, "releasedRevisions": [24, 26, 29, 31] },
    "nextMinorFloor": { "minReleaseRevision": 29, "takesEffectIn": "0.8.0" }
  },
  "breaking": [
    {
      "id": "proxy-usage-v1-removed",
      "components": ["llm-proxy", "hub"],
      "audience": "self-hosted",
      "summary": "…",
      "notes": "https://…/v0.7.0#proxy-usage-v1-removed"
    }
  ],
  "urgency": "normal",
  "rollout": { "canarySoakHours": 24, "hubSoakHours": 6, "hubFirst": false },
  "notes": "https://github.com/agent-harbor/agent-harbor-public/releases/tag/v0.7.0"
}
```

- `api` is HCC-REQ1's window as the release's own build declares it
  ([REST-Service/API.md](REST-Service/API.md#hcc-req1-a-supported-version-window-in-both-directions)),
  and `nextMinorFloor` the floor change HCC-REQ6 announces. A user's hub
  compares them with every build its fleet runs before it starts a rollout.
- `breaking` holds the release's `breaking` and `deprecation` entries
  (Versioning-Strategy.md § Release Manager), each with a link into the
  notes.
- `urgency` is `normal`, `security` or `critical`. A `security` or
  `critical` release's `rollout` may shorten the soaks (to 1 hour, as an
  urgent pin, Live-Upgrades.md § Order of the stages); a user fleet's
  administrator may lengthen them.
- `rollout.hubFirst` is true only for a release whose clients need its hub
  (it should never be, HCC-REQ3; the field exists so that a release that
  breaks the rule says so instead of breaking fleets).

The release manager generates the record from the same entries as the notes;
the release gate (`public-channels-gate`) fails a release whose record is
missing, unsigned, or disagrees with the `apiRevision` of the release's
build. A published record's fields never change. A breaking change found
after publication is appended to `breaking`, the record gains `"revisedAt"`
and is signed again; nothing is removed from it.

## Related Hot-Upgrade Specs

Package payload layout is part of the daemon hot-upgrade contract. The
architecture is specified in
[Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md), and the production-like
test matrix is specified in
[Daemon-Hot-Upgrade-Integration-Test-Design.md](Daemon-Hot-Upgrade-Integration-Test-Design.md).
The [Packaged Component Upgrade Stance](#packaged-component-upgrade-stance)
table below is the machine-checked inventory for package manifests.

## Package Components

Every distributable artifact is composed from these components:

| Component                         | Description                                 | Platforms             | Notes                                                                        |
| --------------------------------- | ------------------------------------------- | --------------------- | ---------------------------------------------------------------------------- |
| `ah` CLI                          | Main CLI tool with embedded webui           | All                   | Standalone binary; webui assets embedded via `rust-embed`                    |
| `llm-api-proxy`                   | LLM API proxy with routing and metrics      | All                   | Request routing, API translation, scenario playback; bundled with CLI        |
| `oq`                              | Org query/schema CLI                        | All                   | Bundled with `ah` in every package (operator decision 2026-11-15); see below |
| `ah-mcp-connector`                | Built-in SaaS connector server              | All                   | Beside `ah` in every package, never on `PATH` (decision S); see below        |
| `agentharborfs-fuse`              | FUSE filesystem host                        | Linux                 | Mounts agent workspaces via FUSE; requires `fuse3` at runtime                |
| `agentharborfs-daemon`            | AgentHarborFS control-plane daemon          | Linux                 | Serves AgentHarborFS branch operations for VM/container interpose sessions   |
| `agentharborfs-interpose-shim`    | AgentHarborFS LD_PRELOAD/DLL interpose shim | Linux, macOS, Windows | Redirects sandboxed file I/O into AgentHarborFS branches                     |
| `ah-fs-snapshots-daemon`          | Privileged sandbox daemon                   | All                   | Required for chroot-based sandboxing; runs as root; LaunchDaemon on macOS    |
| `sandbox-tools`                   | Non-SIP GNU tools for interpose shims       | macOS only            | SIP workaround; see [Sandbox Tools Rationale](#sandbox-tools-rationale)      |
| Agent Harbor Electron app         | Desktop GUI (electron-builder)              | Linux, macOS          | On macOS, serves as the host app bundle for the FSKit extension              |
| `AgentHarborFSKitExtension.appex` | FSKit filesystem extension                  | macOS                 | Requires macOS 15.4+; bundled in `Contents/Extensions/` of Electron app      |
| SwiftUI AgentHarbor.app           | Native SwiftUI application                  | macOS (dev only)      | Development playground; **not** shipped to end users                         |
| AI coding agents                  | Bundled codex, codex-acp, claude-code-acp   | Linux, macOS          | Linux: separate package; macOS: in app bundle Resources                      |
| ah-lib                            | Standard library of prompts and skills      | All                   | Review agents, skills, workflow commands, agent system prompts               |
| Voice runtime                     | Whisper GGML model + Piper TTS runtime      | Windows               | Offline STT model + Piper exe/DLLs/voice; see [Voice](#voice-windows)        |
| Shell completions                 | bash/zsh/fish completions                   | All                   | Generated via `clap_complete` at build time                                  |

`oq` (`github.com/agent-harbor/oq`) is the Org-document query and schema CLI
that Agent Harbor's TypeScript workflows and loops run to read milestone plans
and Manager Journal entries ([Milestones-Files.md § Declarative Org-Document
Schema & oq](../ah-lib/specs/Milestones-Files.md#declarative-org-document-schema--oq-ah-libspecsmilestones-fileschematoml)).
Its Cargo packages are `org-query`, the library `ah` links (crate name
`oq_core`), and `org-query-cli`, whose binary is `oq` (operator decision
2026-11-17). Every package builds it from the revision `Cargo.lock` pins for
`org-query` and installs it in the directory of the `ah` executable (`cli/` in
the app bundles and installers, `bin/` elsewhere): Nix from `nix/packages.nix`
(`oq`, and `oq-portable`, a static musl build, for the native Linux packages,
the portable tarballs and the Electron Linux payload), and the cargo-built
Electron payloads through `scripts/build-oq-from-cargo-lock.py`, which reads the
pin from `Cargo.lock` and installs the `oq` binary of `org-query-cli`. `ah`
names the bundled file in `AH_OQ_BIN` for the processes it starts, so `ah`
itself never depends on an `oq` on `PATH`.

The two Nix builds (`oq` and the musl `oq-musl` behind `oq-portable`) build
`oq` from its pinned upstream revision (operator decision OQ1, 2026-11-23):
each fetches `github.com/agent-harbor/oq` at the revision `Cargo.lock` pins
for `org-query`, with the source hash `nix/packages.nix` checks against that
pin, and runs `cargo build --package org-query-cli --bin oq` on it with oq's
own `Cargo.lock`, the same lock the cargo-built payloads use
(`cargo install --locked`). The workspace source changes on every commit, so
building `oq` from it rebuilt `oq` for every commit in every dev shell and
release job; from the pinned revision the build is reused until the pin
moves. Both builds stay under the shared Cargo registry policy: the workspace
Rust builder, crates.io archives from the static CDN, and the same lock policy
module, applied to `nix/oq-Cargo.lock`, a checked-in copy of oq's lock at the
pinned revision (so evaluation needs no import-from-derivation). The build
refuses a copy that differs from the fetched source's lock, and
`tests/cargo_registry_contract.py` inventories both builds and refuses a git
dependency in that lock. A pin move is the `Cargo.lock` change, the source
revision and hash in `nix/packages.nix`, and a new copy of oq's lock.

The Nix packages and the native Linux packages also put `oq` on `PATH`
(operator decision 2026-11-17). In the Nix packages it is the package's
`bin/oq`. The `agent-harbor` nFPM package (`.deb`,
`.rpm`, `.pkg.tar.zst`, `.apk`) installs `/usr/bin/oq` as the same stable
launcher as `/usr/bin/ah` (`packaging/nfpm/launchers/agent-harbor-launcher`),
which runs `bin/oq` of the activated payload, else of the newest versioned
package source under `/usr/lib/agent-harbor/pkg/`. The native packages ship
`oq` on PATH through the `agent-harbor` package (`/usr/bin/oq`, the same in all
four formats; operator decision 2026-11-17). The Nix-bundler `agent-harbor`
`.deb` and `.rpm` that also linked it are no longer produced (BPP-M2n, operator
decision 2026-11-18).

`/usr/bin/oq` is also the path of an unrelated tool named `oq` (a `jq` wrapper
for YAML and XML, `github.com/Blacksmoke16/oq`). On 2026-11-17 Alpine shipped
it as the `community` package `oq` (v3.21, v3.22, v3.23 and edge), the AUR as
`oq` and `oq-bin`, and Homebrew and nixpkgs as `oq`. Debian (bookworm to sid)
and Ubuntu (jammy, noble, questing) had no package with a file named `oq`, and
Fedora (43 and rawhide) and Arch's official repositories no package named `oq`
(a name lookup, not a file search). Agent Harbor keeps `/usr/bin/oq`
(operator decision 2026-11-19). The `.apk` and Arch packages of `agent-harbor`
declare a conflict with the package `oq`, so the
package manager names the clash: Arch through nFPM's `conflicts:`, and the
`.apk` as the negated dependency `!oq`, apk's own form of a conflict, because
nFPM writes no `conflicts:` into an `.apk`. The `.deb` and `.rpm` declare
none; where a package owning `/usr/bin/oq` is installed, their package
manager's file-ownership check refuses the second package.
`tests/nfpm_oq_conflict_test.py` builds the four formats from the real nFPM
configs and reads the conflict back from each. A Nix profile or environment
holding both reports a `bin/oq` collision. `ah` is unaffected either way,
because it runs the `oq` beside it through `AH_OQ_BIN`.

`ah-mcp-connector` is the stdio MCP server that hosts every built-in Department
SaaS connector ([Department-SaaS-Connectors.md § The connector
server](Department-SaaS-Connectors.md#the-connector-server-ah-mcp-connector)).
The Connector Tool Gateway starts a built-in connector's server only from the
directory of its own `ah` executable's canonical path (beside the real binary,
not beside a link to it), never from `PATH` (operator decision S, approved 2026-11-15; this text
approved 2026-11-21 by operator, relayed by fm-mgr), so every package
installs it there, as it installs `oq`:
the Nix `ah` derivations build it in the same cargo invocation as `ah`
(`ah-binary`, `ah-binary-unwrapped` and the release-channel `ah-release`,
whose `postInstall` fails without it), `ah-mcp-connector-portable`, a static
musl build with no build channel, serves the native Linux packages, the
portable tarballs and the Electron Linux payload of both channels, and the
cargo-built macOS, Linux and Windows payloads build it with `ah` in the
`build-cli-*` recipes. No package adds an `ah-mcp-connector` launcher to
`/usr/bin` or a Homebrew `bin/` link. Every packaged build is built without
the crate's test-only `test-hooks` feature, which only its own tests enable
(a cargo build that also builds the crate's tests unifies it in);
[`scripts/verify-package-completeness.sh`](../scripts/verify-package-completeness.sh)
fails a package whose `ah-mcp-connector` serves the test-only `fixture`
connector, and the release runs that check on the portable binary
(`just verify-portable-ah-mcp-connector`).

---

### WebUI embedding and verification (all `ah`-bearing channels)

Every channel that ships the `ah`/`ah.exe` binary — Nix flake, nixpkgs fork
(via downloaded release artifacts), the nFPM `.deb/.rpm/.apk`/Arch, the
Electron Linux AppImage, portable + musl-static tarballs, the
Homebrew tarball, the macOS app bundle/CLI tarball, and the Windows installer —
MUST ship the WebUI. It is embedded into `ah` at **compile time** by
`rust-embed` (`crates/ah-rest-server/src/webui_assets.rs`, hardcoded folder
`webui/app/dist/client/`). There is **no env-var override** for the embed; the
former `AH_WEBUI_DIST`/`WEBUI_EMBED_DIR` variables were no-ops and were removed.

Build contract:

- The CSR bundle MUST be built (and, for Nix, `git add`-ed) **before** the `ah`
  binary is compiled. The
  macOS/Windows Electron builds run the CSR build before compiling `ah`. The
  Linux packages job builds its nFPM packages and the binaries of its
  portable and musl static tarballs before its embed, and the aarch64
  portable tarball job runs no embed, because their `ah`,
  `ah-fs-snapshots-daemon` and `llm-api-proxy` are release-channel outputs
  (`*-portable-release`, and `ah-musl-release` for the static tarball; next
  bullet). Each job runs the `ah` of its own tarballs and refuses one whose
  `--version` does not report `channel release`
  (`scripts/check_tarball_ah_channel.py`), as the Linux packages job does for
  the nFPM packages' `ah`.
- `git add`-ing the bundle dirties the tree, and the release-channel Nix
  outputs refuse a dirty tree, already at evaluation ([Local-State-Channels.md
  § Build channels](Local-State-Channels.md#build-channels)). A release job
  step that builds or evaluates them therefore runs before the embed in that
  job. The Electron Linux x64 app, whose bundled CLI is the
  `*-portable-release` Nix outputs, is built once per release run, by the
  dedicated Electron x64 job, which has no embed step: with no git-tracked
  bundle the flake builds the CSR bundle itself and embeds that
  (`webuiClientDir` in `nix/packages.nix`). The nFPM packages' release-channel
  payloads are the same derivations as the Electron x64 app's, and they embed
  the same flake-built bundle. `scripts/build-lightweight-packages.sh` selects
  them when `AH_BUILD_CHANNEL=release`, and so does
  `scripts/build-channel-output.sh`, through which the tarballs'
  `just build-portable-*` and `just build-musl-ah` recipes build theirs; both
  take the suffix from `scripts/lib/build-channel.sh`.
- The Linux packages job does not build the Electron app. It reuses the app
  the Electron x64 job built, and so starts only when that job has finished.
  Besides its AppImage, the Electron x64 job uploads the
  `electron-linux-x64-app` artifact: the unpacked app (`linux-unpacked`) that
  electron-builder made the AppImage from, as one tar archive so that file
  modes and links survive, and a manifest of the commit, the app version, the
  archive's SHA-256, two digests of the app tree (with and without file modes)
  and the `*-portable-release` and `ah-background-portable-release`
  derivations whose outputs the app carries. Before its embed, the Linux
  packages job refuses the artifact unless the archive matches the manifest,
  the commit and the version are its own, and its own evaluation of those
  derivations names the same ones. It then unpacks the app where the unified
  `agent-harbor` packages read it. The manifest also records the SHA-256 of
  each file in the app's `resources/cli/`, and the job copies those files,
  each checked against its digest, into a directory from which the nFPM
  packages take their `ah`, `ah-fs-snapshots-daemon`, `llm-api-proxy`, `oq`
  and `ah-mcp-connector` payloads (`AH_CLI_PAYLOAD_DIR`,
  `scripts/build-lightweight-packages.sh`) instead of building them again.
  The `*-portable-release` builds are not byte-reproducible: v0.6.18's run
  built `ah-portable-release` in both jobs, got different bytes, and failed
  the check below (release run 47553558733; the operator chose this fix on
  2026-12-07).
  After building them, it refuses a unified package whose Electron tree does
  not have the manifest's digest. The unified packages and the AppImage that
  `verify-electron-linux` checks therefore carry one app and one CLI, built
  once. The portable and static tarballs still build their own CLI in this
  job until the builds are reproducible
  (`issues/2026-12-07-ah-portable-release-is-not-byte-reproducible.org`). Built in
  both jobs, the app took up to 10 of the Linux packages job's 18 hours
  (release dry run 44049785248, 2026-11-17) while the Electron x64 job built
  the same derivations; with only the pull credential of the binary cache
  (below), an artifact is the way to share it.
- `crates/ah-rest-server/build.rs` declares `rerun-if-changed` on
  `webui/app/dist/client/`, so incremental builds re-embed a rebuilt bundle.
- The embed is `#[allow_missing = true]` (a missing bundle does not fail
  compilation); the guards below turn that silent gap into a hard failure.

Verification contract (post-build/post-install, proves the bundle is _served_):

- `scripts/verify-webui-embed.sh` — preflight: the source CSR bundle exists and
  is usable (`just verify-webui-embed`).
- `scripts/assert-ah-webui-embedded.sh` (+ `.ps1` for Windows) — starts the
  server in the foreground (`ah server start --no-access-point-loop`, with its
  log in the check's own directory), fetches `/`, and FAILS if it is the "WebUI
  not available" fallback rather than the real SPA. Wired into the release jobs:
  the Linux portable binary, the macOS `ah`, and the Windows `ah.exe` each run
  it. `just verify-webui-served <binary>`. The server gets 120 s to answer,
  counted from its spawn (the time `ah`'s own clients allow a daemon,
  `DEFAULT_DAEMON_DISCOVERY_TIMEOUT`). The `.sh` check first runs the binary
  once (`server start --help`), timed and bounded on its own, because the first
  launch of a freshly signed macOS binary is slow before any `ah` code runs. On
  macOS it then prints the unified log of that first launch's window from
  `syspolicyd`, XProtect and `amfid` (`log show`), which the release job also
  uploads as the `macos-first-launch-unified-log` artifact; a host where
  `log show` is missing or refuses gets a note, never a failure (NT1,
  operator's go-ahead 2026-11-25). A server that exits fails the check at once. When the server exits or does not
  answer in time, the check prints the server's output, its log and its exit
  status or process state; a server that answers with the wrong page fails on
  what it served. With `AH_WEBUI_EXPECT_VERSION` set, the `.sh` check also
  fails unless `/api/v1/version` reports exactly that version, so the server
  that answered is the build under test. The macOS release job sets it to the
  workspace version, and points the daemon's app-bundle lookup at an empty
  directory (`AH_TEST_EXEC_HANDOVER_APP_BUNDLE_DIRS`). Otherwise, on a runner
  with the Agent Harbor app installed, the daemon re-execs into that app's CLI
  (a daemon never displaces the bundle).
  `just test-assert-webui-sh` and `just test-assert-webui-ps1` hold this
  contract.
- The distro install verifiers (`scripts/verify-{deb,rpm,alpine,arch}-install.sh`)
  fetch `/` and reject the fallback page for any package that ships `ah`
  (previously they accepted "responds but no assets" as a pass).

---

## Dependency Model

Agent Harbor distinguishes between **hard dependencies** and **soft dependencies**. This
model governs what gets bundled, what gets declared as a package dependency, and what
features degrade gracefully when absent.

### Hard Dependencies

A component is a **hard dependency** when Agent Harbor cannot start or cannot provide its
core value proposition without it. Hard dependencies are resolved in one of two ways:

1. **Bundled directly**: When no upstream package exists for the targeted distribution
   (e.g., `agentharborfs-fuse`, `ah-fs-snapshots-daemon`, `llm-api-proxy`), the component is
   compiled and included in the Agent Harbor package itself.

2. **Declared as a package dependency**: When the component is available from the
   distribution's package manager (e.g., `fuse3`, `tmux`), it is listed as a hard
   dependency in the package metadata (`Depends:` in deb, `Requires:` in rpm).

Hard dependencies include all components listed in the [Package Components](#package-components)
table above, plus the runtime libraries the bundled Electron app links and the system
services needed for sandboxing and filesystem snapshots. The tools that only desktop
automation sessions use are soft dependencies
([System Dependencies](#system-dependencies)). This changes the 2026-04-24 Dependency
Model, which made desktop automation a hard dependency (operator decision 2026-11-21,
Zahary Karadjov; PKG-REQ10).

### Soft Dependencies

A component is a **soft dependency** when its absence disables a specific feature but does
not prevent Agent Harbor from functioning. Soft dependencies are:

- Listed as `Recommends:` (deb/rpm) in package metadata, and as an `optdepend` on Arch
  (nFPM writes one for each `recommends:`), except the rows marked "hard on Arch" in
  [System Dependencies](#system-dependencies). The `.apk` has no weak dependency, so
  there a soft dependency is not declared
- Installed automatically in Nix (where all dependencies are managed declaratively)
- Detected at runtime; missing components trigger a clear warning with install instructions

**Current soft dependencies:**

| Component                                                                                                  | Feature Enabled                                                                                                                   | Detection Method                  |
| ---------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- | --------------------------------- |
| `sway`                                                                                                     | Browser automation without a display; desktop automation sessions                                                                 | `which sway`; `ah health`         |
| Desktop session tools (`wtype`, `at-spi2-core`, `dbus-send`, `grim`, `wf-recorder`, `ffmpeg`, `tesseract`) | Desktop automation, recording, OCR                                                                                                | `which <tool>`; `ah health`       |
| `chromium`                                                                                                 | A real system Chromium for `--browser chromium` and interactive login surfaces; otherwise the bundled Electron app is the browser | `which chromium chromium-browser` |
| `nodejs`                                                                                                   | claude-code-acp, MCP servers                                                                                                      | `which node`                      |
| `ripgrep` (Arch: `optdepends`; Alpine: not declared)                                                       | Fast text and file search for the bundled Codex ([System Dependencies](#system-dependencies), "`agent-harbor-ai-tools`")          | `which rg`; `ah health`           |
| `zellij`                                                                                                   | Alternative terminal multiplexer                                                                                                  | `which zellij`                    |
| `screen`                                                                                                   | Alternative terminal multiplexer                                                                                                  | `which screen`                    |
| GUI test tools                                                                                             | Xvfb, mesa, wl-screenrec                                                                                                          | `which Xvfb`                      |

### Nix Exception

In the Nix package (`agent-harbor` flake output), **all dependencies—hard and soft—are
automatically installed** as part of the Nix closure. There is no distinction at install
time; the Nix derivation pulls in everything. This is by design: Nix users expect
reproducible, complete environments.

### Soft Dependency Support Across Package Formats

| Format                  | Mechanism         | Behavior                                                                                                                  |
| ----------------------- | ----------------- | ------------------------------------------------------------------------------------------------------------------------- |
| `.deb` (APT)            | `Recommends`      | Installed by default; skippable with `--no-install-recommends`                                                            |
| `.rpm` (DNF)            | `Recommends`      | Installed by default (since RPM 4.12 / Fedora 24+)                                                                        |
| `.pkg.tar.zst` (pacman) | `optdepends`      | Listed after the install, never installed; the rows "hard on Arch" are hard ([System Dependencies](#system-dependencies)) |
| `.apk` (Alpine)         | _(not supported)_ | No recommends concept — only hard `depends`                                                                               |
| Nix flake               | Nix closure       | All dependencies installed automatically                                                                                  |

---

## Upgrade-Compatible Runtime Layout

Agent Harbor must support daemon hot upgrades without interrupting existing
`ah agent record` runner processes. Package-managed files are therefore treated
as an installation source, not necessarily as the executable location for
long-lived runners.

The upgrade-safe layout has four concepts:

| Concept          | Meaning                                                                                                                                                        |
| ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Package source   | Files owned by Nix, dpkg/rpm/apk/pacman, Homebrew, the macOS app bundle, or the Windows installer. These may be replaced or removed during package upgrades.   |
| Activation store | Agent Harbor-managed side-by-side runtime payloads. Daemons and session runners execute from here unless the package manager already provides immutable paths. |
| Current pointer  | Atomic symlink, manifest, or launcher configuration selecting the version used for new invocations.                                                            |
| Live references  | Runner manifests and daemon PID files recording which version payloads are still in use. Cleanup must consult these references.                                |

The key invariant is: upgrading a package may change the current pointer for
new sessions, but it must not delete or overwrite the runtime payload of any
live daemon or session runner.

### Installed Version Activation Model

The package/daemon boundary is an **installed version**, not a filesystem
"root". An installed version is a complete directory containing every file that
a new Agent Harbor daemon, session runner, helper process, sandbox shim, or
packaged asset may need after the package manager finishes its upgrade.

There are two storage modes:

- **Managed installed version**: the installer stages or copies the payload into
  the Agent Harbor activation store, normally
  `versions/<version-id>`. Agent Harbor owns the current pointer and may clean
  up the directory after all live references drain.
- **External immutable installed version**: the package manager or user already
  provides an immutable version directory, such as a Nix store path or a
  side-by-side portable tarball extraction. Agent Harbor records that directory
  as current and records live references to it, but cleanup and pinning stay
  with the package manager or user-owned install workflow.

Installers activate either mode with the same CLI contract:

```text
ah server activate-installed-version \
  --installed-version-dir <PATH> \
  --activation-store <PATH> \
  --storage-mode <managed|external-immutable> \
  --runtime-channel <NAME>
```

For managed installations, `--version-id <ID>` is required and
`--installed-version-dir` must be the finalized version directory under the
activation store. For external immutable installations, the package manager must
ensure the directory cannot be garbage-collected or cleaned while live Agent
Harbor processes reference it; package-specific pins such as Nix GC roots are
passed as `--runtime-pin <PATH>` and are created by packaging, not by the Rust
daemon binary.

The CLI command validates and publishes the installed version, then starts the
new daemon generation with the handoff protocol if an old daemon is live. It
does not copy package files, create Nix GC roots, install LaunchDaemons, rewrite
Homebrew kegs, or disable MSI Restart Manager behavior. Those steps remain the
responsibility of the package integration.

### Canonical Locations

| Channel                  | Package source                                       | Activation store                                                                                                                                                                                               | Current launcher                                          |
| ------------------------ | ---------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------- |
| Nix profile/home-manager | `/nix/store/<hash>-...` via profile symlinks         | Nix store path plus explicit runner GC root                                                                                                                                                                    | Profile `bin/ah`                                          |
| Linux native packages    | `/usr/lib/agent-harbor/pkg/<version>/`               | `/var/lib/agent-harbor/versions/<version>/`, written by root; each other user's live references and pins in `/var/lib/agent-harbor/users/<uid>/` ([Store access by other users](#store-access-by-other-users)) | `/usr/bin/ah` launcher                                    |
| Portable tarball         | User-owned side-by-side extracted tarball directory  | Same external immutable directory; Agent Harbor records live references but does not delete it                                                                                                                 | Stable `ah` launcher resolving activation-store `current` |
| macOS DMG/cask           | `/Applications/Agent Harbor.app/Contents/Resources/` | `~/Library/Application Support/Agent Harbor/versions/<version>/` for user daemons/runners; `/Library/Application Support/Agent Harbor/privileged/versions/<version>/` for privileged helpers                   | `/usr/local/bin/ah` launcher                              |
| Homebrew formula         | `$(brew --cellar)/agent-harbor/<version>/`           | `$(brew --prefix)/var/agent-harbor/versions/<version>/` unless running directly from a pinned keg                                                                                                              | Homebrew `bin/ah` wrapper                                 |
| Windows MSI              | `<install dir>\\resources\\`                         | `%ProgramData%\\Agent Harbor\\versions\\<version>\\` for per-machine installs or `%LOCALAPPDATA%\\Agent Harbor\\versions\\<version>\\` for per-user installs                                                   | Stable `ah.exe` launcher                                  |

The activation store contains every file a runner may need after the
package source changes: `ah`, `llm-api-proxy`, bundled agent helpers, `ah-lib`,
sandbox/interpose helpers, and platform-specific DLLs or dylibs. If a platform
uses direct immutable execution instead of copying into the activation store,
the runner must record that immutable root and prevent cleanup while active.

Linux has no AppImage row. Until 2026-11-18 the table listed a "Linux AppImage"
channel: side-by-side roots that expose `bin/ah` and start a CLI AppImage. No
release ever shipped a CLI AppImage, and the operator retired the channel on
2026-11-18 (Zahary Karadjov). The Electron desktop app's AppImage is not an
installed-version activation channel either: it creates no side-by-side root,
and its processes run from the image's own mount
([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) facts A1, A2 and A9). A Linux
install without a package manager uses the portable tarball row.

#### Store access by other users

☐ Approved, not implemented (BPP-M2q). Approved by Zahary Karadjov,
2026-11-25 (bpp-answers-2026-11-25.md Part 12, AS1 to AS3 and AS7).

A store that a package's root script creates, such as the Linux native
packages' `/var/lib/agent-harbor`, is used by every local user, while only
root writes its versions, its current pointer and its own `live-references/`
and `terminal-releases/`.

- **Reads.** Opening an existing store creates nothing. Reading it (the
  current pointer, version roots, live references) takes the store's gate,
  `.activation-mutation.lock`, as a shared lock on a read-only handle, so
  reads still exclude writers. The package creates the gate (mode 0644) and
  every directory; a process that does not own the store and finds either
  missing fails, naming the store.
- **Scope.** A process that can write the store root uses the store's own
  directories. Any other process records its live references, its
  session-obligation pins and their terminal-release fences in
  `users/<uid>/` of the store (mode 0700, owned by that uid; its own
  `.activation-mutation.lock`, `live-references/` and `terminal-releases/`),
  and nowhere else. It refuses a `users/<uid>/` that is not a directory owned
  by its uid, naming the path and the fix.
- **Locks.** Adding a reference or pin holds the store's gate shared, then the
  user's gate exclusive, in that order. Removing one, or a terminal release,
  holds the user's gate only. Staging, activation and cleanup hold the
  store's gate exclusive. A root writer waits for it at most 120 seconds
  (configurable), then fails and names each holder (PID, user, command); a
  failed activation leaves the current pointer unchanged.
- **The package's part.** The package creates `users/` (mode 1733, owned by
  root: a user can create an entry but cannot list or remove another's) and,
  at each install and upgrade, `users/<uid>/` for every existing account in
  `UID_MIN..UID_MAX` of `/etc/login.defs`.
- **Cleanup.** Besides the store's own references, cleanup counts as a
  blocker every reference in every `users/<uid>/live-references/` and every
  running process whose executable or a mapped file is under the version
  (`/proc/<pid>/exe`, `/proc/<pid>/maps`). It opens user files without
  following links and without blocking, accepts only regular files of
  bounded size, never writes, renames or removes anything under `users/`,
  and never acts on a GC root that a user reference names. A user directory
  that it cannot read or parse, or whose owner is not the uid it is named
  after, blocks cleanup of every version and is reported, as are the
  references of a uid with no account.

The store's own directories stay root-only, so no user can change what root
reads or deletes, and users never share a writable directory or a lock. A
user can delay root's activation or cleanup by holding the gate, at most
for the bounded wait, and can keep a version installed by referencing it, as
a process running from it does. <!-- AS1 (B2) and AS2, decided by Zahary
Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md Part 12); the design and the
rejected options A, B and C are in bpp-activation-store-question.md. -->

### Activation Procedure

Installers and package post-install hooks activate a new version as follows:

1. Stage the new payload into a temporary activation directory on the same
   filesystem as the final activation store, or prove that the package manager
   already supplies an immutable installed-version directory.
2. Verify signatures, checksums, executable bits, code-signing metadata, and
   required bundled files.
3. For managed installations, rename the staged directory into
   `versions/<version>` atomically. A split package goes through the same
   steps with a complete version: its hook builds one in the staging directory
   from the files the version already has and its own, verifies it, and moves
   it into place in one step. No hook copies files one by one into
   `versions/<version>`. ☐ Not implemented for a version that already
   exists. What happens when that version is in use is not decided.
   _Design choice, 2026-12-21._
4. Call `ah server activate-installed-version` with the finalized installed
   version directory, storage mode, runtime channel, and any package-manager
   pin.
5. If a live Agent Harbor daemon is active, the activation command first asks
   the new daemon binary to complete the hot-upgrade handoff. It publishes the
   current pointer only after the successor daemon has taken over; if the
   successor fails before takeover, the previous current pointer remains in
   place. If no daemon is active, activation succeeds after publishing the
   current pointer and the next `ah` invocation starts the new version.
   Except that a live daemon that already runs what the activation would start is kept,
   and only the current pointer is published: its identity executable is the
   daemon binary the activation would hand over to and, where the process's
   environment is readable (Linux), its `AH_RUNTIME_ROOT` names the installed
   version and its `AH_ACTIVATION_STORE` the store. `home-switch` activates on
   every switch, so without this rule an unchanged pin restarted the daemon
   every time (issue
   `2026-11-04-every-home-switch-restarts-the-daemon-even-on-an-unchanged-pin`).
6. Leave older activation directories in place while runner manifests or daemon
   PID files reference them.

**System-managed hosts.** A system activation runs as root and cannot perform
step 4 for a user's daemon. On such hosts the system integration arranges for
step 4 to run as each user, in the user's own session, and never runs it as
root: NixOS through `system.userActivationScripts` (run per user by
`switch-to-configuration`), nix-darwin through a run-once LaunchAgent that
nix-darwin loads in the primary user's GUI session when the package changes.
Details are in `specs/Daemon-Hot-Upgrades.md`, "Nix".

Cleanup is a separate operation. It removes only activation directories with no
live references and an age greater than the configured retention window. Manual
cleanup commands must print the live process references that block removal.

The package-neutral cleanup entry point is:

```text
ah server cleanup-installed-version \
  --activation-store <PATH> \
  --storage-mode <managed|external-immutable>
```

Managed cleanup also passes `--version-id <ID>` and removes only non-current
activation-store versions with no live references. External immutable cleanup
probes pass `--installed-version-dir <PATH>`; Agent Harbor checks its live
references and then reports that the root is package-manager-owned rather than
deleting it. This lets Nix, Homebrew, tarball, macOS, and Windows
integrations ask whether Agent Harbor still references an old package root
while leaving actual package garbage collection to the owning package manager
or installer.

### Cleanup, Final Uninstall, and Forced Destructive Uninstall

Cleanup and uninstall paths must preserve the hot-upgrade invariant: no normal
package operation deletes an installed version while a live daemon, runner,
mount host, mapped shim, voice runtime, or external reference points at it.

Normal cleanup is retention maintenance. It may delete only managed,
non-current activation-store versions with no live references, and it may probe
external immutable package roots so the owning package manager can decide
whether its own garbage collection is allowed. Final uninstall is the ordinary
package-manager removal path. It removes launchers, service metadata, desktop
integration, package-owned files, and activation metadata only when doing so
does not break live references; otherwise it leaves the referenced payload and
prints the blocker. Forced destructive uninstall is an explicit operator action
with data-loss wording. It may stop Agent Harbor services, terminate Agent
Harbor-owned daemons/runners, unmount AgentHarborFS mounts, remove activation-store
state, and remove package pins or delayed-delete records for Agent Harbor files.
It must not silently remove arbitrary user workspaces, project directories, or
portable roots outside the paths explicitly named by the operator.

| Channel                  | Normal cleanup and probes                                                                                                                                                                                                                                                                                                                                          | Final uninstall                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Forced destructive uninstall                                                                                                                                                                                                                                                                                          |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Nix profile/home-manager | Probe external immutable `/nix/store` roots with `cleanup-installed-version --storage-mode external-immutable`; remove Agent Harbor-created daemon or runner GC roots only after no live references use them.                                                                                                                                                      | Remove Home Manager/profile activation wiring, shell integration, user service metadata, and Agent Harbor activation metadata that has no live references; leave referenced store paths pinned until the references drain.                                                                                                                                                                                                                                                                                                                                                                                    | Stop the user service, terminate Agent Harbor daemons/runners after explicit confirmation, remove Agent Harbor activation metadata and indirect GC roots, then allow normal Nix garbage collection to collect unreferenced store paths.                                                                               |
| Linux native packages    | Delete old managed `/var/lib/agent-harbor/versions/<version>/` directories only when they are non-current, older than retention, and unreferenced: no reference in `live-references/` or in any `users/<uid>/live-references/`, and no running process executing or mapping a file under them; probe package source directories before package purge removes them. | Remove `/usr/bin/ah` launcher, package source under `/usr/lib/agent-harbor/pkg/<version>/`, service metadata, completions, and desktop files; preserve activation-store versions with live references and report blockers.                                                                                                                                                                                                                                                                                                                                                                                    | Stop systemd/user services and privileged helpers, terminate Agent Harbor daemons/runners/mount hosts if requested, unmount AgentHarborFS mounts, remove `/var/lib/agent-harbor` activation versions and live-reference metadata, every user's `users/<uid>/` included, and purge Agent Harbor package/service files. |
| Portable tarball         | Probe side-by-side extracted tarball roots; never delete user-owned extraction directories from normal cleanup.                                                                                                                                                                                                                                                    | Remove stable launchers, shell integration, current pointers, and activation metadata that is not live; leave extracted tarball directories for the user to delete.                                                                                                                                                                                                                                                                                                                                                                                                                                           | Stop Agent Harbor processes, remove activation-store state and stable launchers, and delete extracted tarball roots only when the operator explicitly supplies those paths.                                                                                                                                           |
| macOS DMG/cask           | Delete old user activation-store versions and privileged helper versions only when unreferenced; probe moved-aside app bundles before deferred cleanup.                                                                                                                                                                                                            | Remove the app bundle, stable CLI launcher, LaunchAgent, LaunchDaemon plist, desktop/LaunchServices integration, and unreferenced user or privileged activation payloads; app drag-to-trash alone is not final uninstall of privileged helpers.                                                                                                                                                                                                                                                                                                                                                               | Boot out LaunchAgent/LaunchDaemon jobs, terminate Agent Harbor daemons/runners, unmount AgentHarborFS/FSKit mounts, remove user and privileged activation stores, remove moved-aside bundles, and remove Agent Harbor plists/log directories after explicit administrator confirmation.                               |
| Homebrew formula         | Probe old Cellar kegs as external immutable roots or delete Homebrew-managed activation-store copies only when unreferenced; Homebrew cleanup must not remove a keg still pinned by a live runner.                                                                                                                                                                 | Remove formula/cask wrappers, completions, service files, and unreferenced activation-store versions; leave pinned kegs or activation payloads until live references drain.                                                                                                                                                                                                                                                                                                                                                                                                                                   | Stop Homebrew services, terminate Agent Harbor processes after confirmation, remove Agent Harbor activation state, remove AH-created pins, and allow `brew cleanup` or explicit keg deletion to remove unreferenced package roots.                                                                                    |
| Windows MSI              | Delete old `%ProgramData%\Agent Harbor\versions\<version>\` or `%LOCALAPPDATA%\Agent Harbor\versions\<version>\` directories only when unreferenced; for locked files, schedule delayed deletion only after references are gone.                                                                                                                                   | Remove stable `ah.exe` launchers, Start Menu and PATH integration, services, installer registry entries, and unreferenced activation versions; preserve locked or live-referenced EXE, DLL, model, and shim payloads. The MSI's uninstall stops no process: with Agent Harbor running it warns, removes files not in use, and moves files in use aside to be deleted at the next restart (exit `0`, or `3010` when a file cannot be moved); before the activation store exists, a live session that later starts another program from the installation directory fails ([Windows Updates](#windows-updates)). | Stop Windows services, terminate Agent Harbor daemons/runners, unmount WinFsp mounts, remove ProgramData/LocalAppData activation stores, remove registry/PATH integration, and schedule `MoveFileEx` delayed deletion for remaining locked Agent Harbor files.                                                        |

<!-- S3b (the Linux native packages row's cleanup and forced-uninstall cells),
approved by Zahary Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md Part 12,
AS3); not implemented until BPP-M2q. -->

### Package Script Rules

Package scripts must distinguish an upgrade from a final uninstall. Upgrade
scripts may reload service-manager metadata and activate the new payload, but
they must not stop the user daemon, stop active runners, or remove activation
directories with live references.

Format-specific requirements:

- Debian/Ubuntu packages must treat `prerm upgrade` as an upgrade path and
  avoid stopping services there. Final cleanup belongs in `prerm remove` or
  purge handling. Debian Policy documents the upgrade-specific maintainer
  script calls in its maintainer-script installation procedure:
  <https://www.debian.org/doc/debian-policy/ch-maintainerscripts.html>.
- RPM packages must stop services only when the scriptlet argument indicates
  final erase. Red Hat's packaging guidance shows `%preun` checking `$1 -eq 0`
  for removal, not upgrade:
  <https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/8/html/packaging_and_distributing_software/advanced-topics>.
- nFPM configs must use format-specific upgrade hooks where the package format
  exposes them, especially APK and Arch. nFPM documents `preupgrade` and
  `postupgrade` hooks for those formats:
  <https://nfpm.goreleaser.com/docs/configuration/>.
- Homebrew cleanup can remove old Cellar versions. Formula and cask installs
  must either execute runners from the activation store or create explicit
  runner references that prevent Agent Harbor cleanup from deleting the active
  version. Homebrew documents that `brew cleanup` removes old installed
  formula versions:
  <https://docs.brew.sh/Manpage#cleanup-options-formula-cask->.
- Windows installers must not rely on overwriting files used by running
  runners. The Windows installer may schedule delayed deletion for abandoned
  payloads using `MoveFileEx` with delayed-until-reboot semantics, but normal
  upgrades must avoid reboot by executing runners from side-by-side activation
  directories. See Microsoft's `MoveFileEx` documentation:
  <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexa>.
- The MSI disables Restart Manager's shutdown (`MSIRESTARTMANAGERCONTROL=Disable`),
  because Windows Installer's silent installs "always shut down applications
  and services" through it, and it refuses an install, upgrade or repair,
  killing nothing, while any process runs from its installation directory
  (`AhRefuseWhileRunning`, [Windows Updates](#windows-updates)). Disabling
  Restart Manager is not by itself the protection of active sessions: alone,
  it only leaves files in use to be replaced at the next restart. The refusal
  protects them, and, once runners execute from the activation store,
  side-by-side activation does. A final uninstall is not refused; it warns and
  kills nothing ([Windows Updates](#windows-updates)). Microsoft documents
  Restart Manager as an installer facility that can shut down applications and
  services associated with files in use:
  <https://learn.microsoft.com/en-us/windows/win32/rstmgr/restart-manager-portal>,
  <https://learn.microsoft.com/en-us/windows/win32/msi/using-windows-installer-with-restart-manager>,
  <https://learn.microsoft.com/en-us/windows/win32/msi/msirestartmanagercontrol>.
  <!-- Amended by UPD2 (b) and UPD3, approved by Zahary Karadjov, 2026-11-25
  (bpp-answers-2026-11-25.md Part 8). The rule said "MSI packages must not
  rely on disabling Restart Manager to protect active sessions"; the approved
  guard disables it for the purpose of never shutting an application down,
  and keeps the refusal as the protection. -->

### Packaged Component Upgrade Stance

Every packaged component must have an explicit upgrade policy. The default is:
long-running processes keep using the version they started from, and only new
invocations use the activated current version. Components that cannot satisfy
that rule must be documented as non-hot-upgrade-capable and isolated from the
daemon handoff claim.

| Component                                                                                         | Packaged in                                                                          | Runtime owner                                                           | Upgrade stance                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| ------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah` CLI, daemon, TUI, WebUI host                                                                 | Nix, native Linux, Homebrew, Electron, Windows, portable                             | User daemon, TUI, short CLI invocations, session runners                | Hot-upgrade target. Long-lived daemon and runner processes execute from immutable Nix paths or activation-store versions. New CLI invocations resolve through the current launcher.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `ah agent record` runner mode                                                                     | Same binary as `ah`                                                                  | Per-session runner process                                              | Existing runner processes stay on their original version until their session upgrades at a safe checkpoint ([Live-Upgrades.md](Live-Upgrades.md#agent-upgrades): an agent upgrade under `eager` or by `ah upgrade <agent>`; an Agent Harbor update alone never restarts them), when a new runner from the current version replaces them, and a crash or reboot recovery runs the current runner (Live-Upgrades.md § Which Binaries a Restart Uses). They own PTY/stdio, follower sockets, and backlog. New sessions use the current activated `ah`.                                                                                                                                                                                                                                                                                   |
| Direct agent launchers (`ah codex`, `ah claude`)                                                  | Same binary as `ah`                                                                  | Short parent CLI plus child runner/agent process                        | Recording-enabled launches re-enter through `ah agent record`; old launch parents may exit, while runner and agent payloads remain pinned until the session moves at a safe checkpoint or a recovery ([Live-Upgrades.md § Which Binaries a Restart Uses](Live-Upgrades.md#which-binaries-a-restart-uses)). Non-recording launches are not adoption targets.                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `llm-api-proxy`                                                                                   | Nix, native Linux, Homebrew, Electron, Windows, portable, LLM proxy server image     | Daemon/session sidecar or test harness                                  | Treat as runner-capable. Session-scoped proxy processes (the relay in the agent's tree) restart with their agent at a version transition or recovery and run the new runner's version; otherwise they remain on their started version. New sessions use current. Shared daemon-owned proxy instances must drain and reconnect clients. The payload also ships the scenario files the version probe of an untested agent release replays ([Live-Upgrades.md § Versions no declaration covers](Live-Upgrades.md#versions-no-declaration-covers)). In the `llm-proxy` image, an update replaces the container on the same volume ([§ Server role images](#server-role-images)).                                                                                                                                                          |
| `ah-mcp-connector`                                                                                | Nix, native Linux, Homebrew, Electron, Windows, portable                             | Child of a session's Connector Tool Gateway                             | Session-scoped, started per connector by the gateway from beside the `ah` that runs it (decision S, [Department-SaaS-Connectors.md § The connector server](Department-SaaS-Connectors.md#the-connector-server-ah-mcp-connector)). A running server stays on its started version until its session's agent restarts it with its gateway; new gateways start the server beside the current activated `ah`. Holds no state across restarts and is never shared between sessions.                                                                                                                                                                                                                                                                                                                                                         |
| `oq`                                                                                              | Nix, native Linux, Electron, Windows, portable                                       | Short-lived child of `ah` and of the TypeScript plan readers it starts  | Stateless one-shot CLI with no hot-upgrade participation of its own. It is part of the payload of the `ah` it ships beside: `ah` names that file in `AH_OQ_BIN` for the processes it starts, so a daemon or runner still on an older version keeps starting its own version's `oq` until it restarts, and new invocations through the `/usr/bin/oq` or `bin/oq` stable launcher use the activated current version. Cleanup keeps it as long as it keeps the `ah` payload beside it.                                                                                                                                                                                                                                                                                                                                                   |
| `ah-lib` runtime assets                                                                           | All full packages and Electron bundles                                               | Agents, loop driver, review/workflow code                               | Versioned data payload. Each runner records the `ah-lib` directory it started with. New sessions use current. Cleanup refuses directories still referenced by runner manifests.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Bundled AI tools: `codex`, `codex-acp`, `codex-code-mode-host`                                    | nFPM `agent-harbor-ai-tools`, Nix, selected bundles, portable                        | Third-party agent subprocesses                                          | Existing child processes are never restarted _by the package upgrade itself_. Under the `eager` agent policy, or `ah upgrade <agent>`, a session moves to the current tool payload at a safe checkpoint ([Live-Upgrades.md](Live-Upgrades.md#agent-upgrades)); the previous payload stays pinned until the session no longer uses it. New sessions use the activated current tool payload. `codex-code-mode-host` is not started by Agent Harbor: `codex` spawns it from the directory of its own executable ([macOS App Bundle Structure](#macos-app-bundle-structure), "Bundled AI agents"), so it belongs to the `codex` payload beside it and follows `codex`.                                                                                                                                                                    |
| `claude-code-acp` and npm payload                                                                 | nFPM `agent-harbor-ai-tools`, Nix, selected bundles, portable                        | Third-party ACP subprocess and Node.js module tree                      | Same as bundled AI tools. The whole adapter tree is a versioned payload because lazy module loads can occur after upgrade. External Node.js itself is an OS dependency.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Node.js runtime                                                                                   | NixOS WebUI module, native Linux dependency, Electron/Windows payloads               | WebUI server process, Electron, ACP adapters                            | Treat as an external runtime dependency. Agent Harbor must not kill live Node.js-backed sessions or services during package upgrade; immutable Nix store paths or package-manager ownership pin live processes.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `agentharborfs-fuse` / `agentharborfs-fuse-host`                                                  | `agent-harbor-fs`, full native Linux, Nix, selected bundles, portable                | Mount host process                                                      | Active mounts keep their original host process and payload. Package upgrade must not unmount. New mounts use current. Cleanup refuses payloads with live mount hosts.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `agentharborfs-winfsp-host.exe`                                                                   | Windows Electron installer                                                           | Windows AgentHarborFS mount host                                        | Same as FUSE. WinFsp itself is an external prerequisite; the host executable lives in activation store and is never overwritten while a mount is live.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `ah_sandbox_interpose_shim.dll`                                                                   | Windows Electron installer                                                           | Injected DLL mapped into sandboxed child processes                      | Activation-store only. The installer must never overwrite the mapped DLL. Cleanup is allowed only after no live process maps that version directory.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| macOS/Linux interpose shims and sandbox tools                                                     | Electron macOS bundle, Nix, native Linux/nFPM, portable                              | Sandboxed child processes                                               | Versioned helper payload. Existing sandboxed children keep mapped dylibs/so files. New sessions use current. Cleanup checks runner manifests and process image mappings when available.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `ah-fs-snapshots-daemon`                                                                          | Native Linux, Homebrew, Electron macOS, Nix, portable                                | Privileged service                                                      | Not part of per-user daemon hot handoff. Package upgrade must not stop it. Replaced by idle exit: under socket activation it exits after an idle period with no live work, and the next connection starts the current binary. Under OpenRC, which has no socket activation, it is replaced by idle re-exec: after the package's upgrade hook requests it, the daemon executes the current binary in its own process at its first moment with no live work, keeping its socket ([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md#privileged-snapshot-daemon-replacement)). Final uninstall stops it.                                                                                                                                                                                                                                    |
| `agentharborfs-daemon`                                                                            | Nix, native Linux, portable                                                          | In-VM AgentHarborFS control-plane service                               | In-VM control-plane daemon (SC31) serving active AgentHarborFS mounts over a Unix socket. Not part of per-user daemon hot handoff: package upgrade must not stop it or unmount live mounts. New sessions use current; a separate privileged rolling restart or final uninstall handles service replacement.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| systemd and launchd service metadata                                                              | Native Linux, Homebrew/macOS install flow, Electron macOS resources                  | Service manager                                                         | Metadata may be installed and reloaded during upgrade. Running services are not stopped on package upgrade; changed `ExecStart` takes effect on explicit restart or socket activation.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| macOS FSKit extension                                                                             | Electron macOS bundle                                                                | macOS system extension service                                          | Not hot-swapped under active mounts. Upgrade is staged, then activated only after OS approval and mount drain; old extension payload remains until inactive.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Electron app resources and GUI shell                                                              | Electron packages, native Linux/nFPM, Homebrew cask                                  | Desktop UI process                                                      | GUI may be relaunched independently. Running GUI processes are not force-quit to protect active sessions. An AppleEvent quit of a GUI with no live sessions is not a force-quit; a fleet deploy leaves a GUI with live sessions running and reports `pending restart` (PKG-REQ8 item 13, operator decision 2026-11-24). CLI/runtime payloads are activated outside the app bundle.                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Background Process (`ah-background`)                                                              | Electron (macOS LoginItems bundle, Linux and Windows `resources/cli`), Nix, portable | Per-user desktop process: tray, global shortcuts, launcher, voice entry | Same stance as the GUI shell: relaunched independently, never force-quit by a package upgrade. A SIGTERM restart via launchd is not a force-quit (PKG-REQ8 item 13, 2026-11-24). It holds no session state and is not part of the daemon handoff or runner adoption. The running instance keeps the binary it started from until it exits (tray quit, logout); a copy of the new version started beside it exits at once on the single-instance lock ([Agent-Harbor-GUI.md § Background Process Problems](Agent-Harbor-GUI.md#background-process-problems) B4, B5), so the new version runs from the next start by the login registration or the app. On macOS an idle instance started by its launchd job relaunches itself onto a replaced bundle (PKG-REQ8 item 13, BPP-M4 (j); approved 2026-12-04 by ZK, BPP 2026-12-04 item 2). |
| `ah-update-helper.exe` (BPP-M2u, planned)                                                         | Windows MSI (`resources/cli`)                                                        | The app's update check; the update's apply step                         | Stateless. The check runs from the installation directory; the apply step runs only from its private copy under `%LOCALAPPDATA%\Agent Harbor\updates\`, so an upgrade replaces the installed file freely and no process of ours holds it. It never kills a process: it runs `msiexec` only when nothing runs from the installation directory ([Windows Updates](#windows-updates)).                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Windows voice models and local voice runtime                                                      | Windows Electron installer                                                           | `ah voice` and voice-enabled sessions                                   | Versioned data/runtime payload under activation store. Existing voice sessions keep the model/runtime directory they opened. New sessions use current. Cleanup refuses live references.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Desktop automation tools (`sway`, Appium, OCR)                                                    | Nix closure, native Linux (nFPM), portable bundle, or native package dependencies    | OS packages or child processes                                          | External dependencies are not hot-upgraded by Agent Harbor. AH package hooks must not kill existing desktop sessions; new sessions may observe the OS package manager's current version.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Browser/Playwright/Electron automation payloads                                                   | Nix closure, Electron bundle, native dependencies                                    | Browser automation child processes                                      | Session-owned browser processes keep their started binaries and profile directories. New sessions use current. Package-level replacement must not delete active profiles or payloads.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ONNX Runtime dylib closure                                                                        | Electron macOS bundle, portable                                                      | `ah` semantic index and local voice/VAD runtime                         | Versioned runtime library payload. Existing processes keep the dylibs loaded from their started bundle or extracted root. New invocations use the currently activated payload; cleanup refuses roots still referenced by live processes.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Shell completions, desktop entries, URL handlers                                                  | Native Linux, Homebrew, Electron installers                                          | Stateless shell/desktop integration                                     | Safe to replace during upgrade. These files do not carry session state and are not part of runner adoption.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| polkit action policy (`org.agentharbor.approval.policy`)                                          | Native Linux (nFPM `agent-harbor`)                                                   | polkitd, read at each authorization check                               | Stateless system policy data. Safe to replace during upgrade: polkitd reads the new file at the next authorization check, so a running daemon or runner is authorized under the installed policy from then on. It carries no session state, is not part of runner adoption or the daemon handoff, and final removal deletes it.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Electron app AppArmor profile (`/etc/apparmor.d/agent-harbor`)                                    | Native Linux (nFPM)                                                                  | Host security policy, outside the payload                               | Copied by postinstall from the versioned payload and replaced on each upgrade. Its attachment covers every `versions/*` and `pkg/*` app, so older runners stay covered. Removed only on final removal.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Stable launchers and current pointers                                                             | All non-Nix side-by-side installs                                                    | Short wrapper process                                                   | Must be tiny, backward-compatible, and replaceable. They select the current version for new invocations only and never rewrite live payloads.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Portable tarball                                                                                  | Portable release artifacts                                                           | User-managed extracted path                                             | Hot upgrade requires user-managed side-by-side extraction/current pointer roots. Overwriting an extracted live directory voids the guarantee.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Electron Linux AppImage                                                                           | Electron Linux release artifact                                                      | The desktop app's processes, run from the image's mount                 | Not an installed-version activation channel (see [Canonical Locations](#canonical-locations)); no hot upgrade is claimed. A new version is a new file ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) A9).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Package hooks and installer scripts                                                               | nFPM scripts, Homebrew formula/cask, Electron MSI, install scripts                   | Package managers, service managers, app installers                      | Upgrade hooks may activate payloads and reload metadata, but must not stop live user daemons, session runners, mount hosts, or snapshot services. Final removal is the only stop path. The Windows MSI disables Restart Manager's shutdown (`MSIRESTARTMANAGERCONTROL=Disable`) and refuses an install, upgrade or repair, killing nothing, while any process runs from its installation directory; its final uninstall is not refused but stops nothing either: it warns, and files in use are removed at the next restart ([Windows Updates](#windows-updates)). So on Windows final removal stays the only stop path, and of its two forms only a forced destructive uninstall stops anything.                                                                                                                                     |
| `ah-followerd` and fleet follower payloads                                                        | Nix, VM recipes                                                                      | Fleet follower daemon and VM harnesses                                  | Outside the per-user daemon handoff. Fleet followers use service-manager or VM rolling replacement; upgrades must not kill local session runners or delete payloads used by active followers.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Linux VM session tools (`qemu-system-*`, `qemu-img`, `cloud-localds`, `ssh`, `scp`, `ssh-keygen`) | Nix closure and native Linux dependencies                                            | Per-session VM launchers                                                | External helper programs for local QEMU/KVM sessions. Existing VM processes and SSH/control channels are not restarted for package upgrade; new VM sessions use the current helper payload or OS package manager version.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `ah-rest-server`, `ah-admin-api`, `ah-access-pointd`, `ah-billing`                                | Nix, NixOS modules, the hub server image (`ah server start`), Docker admin image     | Server/API/access-point/billing services                                | Server, API, access-point, and billing deployment processes are not adopted by the local daemon hot-upgrade protocol. Use rolling deployment or explicit service restart; package cleanup must preserve live process payloads.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `ah-migrate`                                                                                      | Nix, NixOS modules                                                                   | One-shot hosted schema migration service                                | Not a long-lived hot-upgrade participant. Deployment must run the new immutable migrator payload to completion before starting the matching serving release. Never replace a running migrator payload in place, and retain it until its one-shot unit exits.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |

The integration tests for hot upgrades must keep this table executable: any
new packaged component needs either an activation-store/pinning assertion or an
explicit statement that it is outside the uninterrupted-upgrade guarantee.

<!-- The Electron app AppArmor profile row (BPP-M2p S1): approved as proposed
by Zahary Karadjov on 2026-11-25 (bpp-answers-2026-11-25.md;
bpp-m2p-s1-apparmor-stance-question.md). -->

---

## ah-lib Standard Library

Agent Harbor ships a **standard library** (`ah-lib`) of runtime assets consumed by agents
and the orchestration system. These include review agent prompts, skill definitions,
workflow commands, and agent system prompts.

### Directory Structure

```
ah-lib/
├── review-agents/
│   ├── Shared-Review-Harness.md           # Template for all reviewers
│   ├── Security-Reviewer.md
│   ├── Test-Integrity-Reviewer.md
│   ├── Goal-Adherence-Reviewer.md
│   ├── ... (12 reviewer prompts total)
│   └── Accessibility-Reviewer.md
├── skills/
│   └── Desktop-Automation.md              # Agent capability guidelines
├── agents/
│   ├── Implementation-Agent.md            # Coding agent system prompt
│   └── Manager-Agent.md                   # Orchestration agent system prompt
├── workflows/
│   └── (standard workflow commands)
└── README.md
```

### Distribution

ah-lib is included in **every** distribution format:

| Format                 | Location                                  |
| ---------------------- | ----------------------------------------- |
| Nix package            | `$out/share/agent-harbor/ah-lib/`         |
| .deb / .rpm / .apk     | `/usr/share/agent-harbor/ah-lib/`         |
| Portable tarball       | `agent-harbor-portable-*/share/ah-lib/`   |
| macOS app bundle       | `Contents/Resources/ah-lib/`              |
| Rust binary (fallback) | Embedded via `rust-embed` at compile time |

Packaged launchers expose the active copy as `AH_LIB_DIR`. When that variable
is absent, the CLI also discovers the standard package layouts relative to
`AH_RUNTIME_ROOT` or its own executable. This keeps activated native packages,
portable tarballs, and the macOS app bundle relocatable. The embedded copy is a
final fallback, not a substitute for a distribution's shipped runtime assets.
An explicitly supplied `AH_LIB_DIR` is authoritative: if it is missing or
incomplete, asset loading fails with that base path in the diagnostic rather
than silently using executable-relative or embedded assets.

#### Compiled workflows and the Node.js packages they load

`ah exec <workflow>` and the review loops run ah-lib's compiled scripts,
`ah-lib/dist/workflows/*.js` and `ah-lib/dist/loops/*.js`, with Node.js. Those
scripts `require()` `@agent-harbor/workflow-sdk`, `@agent-harbor/sdk` and
`@agent-harbor/milestones-file`, which in turn load registry packages
(`commander`, `zod`). In a checkout, Node.js finds them in the workspace's
`node_modules`; an installed copy of ah-lib has no such tree above it.

The Electron bundles (the macOS DMG and pkg, the Windows installers and the
Linux Electron packages) therefore ship `ah-lib/dist` compiled, and beside it
`ah-lib/node_modules` holding exactly that closure. That is the first
`node_modules` Node.js reaches from `ah-lib/dist/...`
([Loading from node_modules folders](https://nodejs.org/api/modules.html#loading-from-node_modules-folders)).
`just stage-ah-lib-runtime` compiles ah-lib (`build-loop-driver`) and stages
the closure into `target/ah-lib-runtime/node_modules`
(`scripts/stage-ah-lib-runtime.py`):

- the packages ah-lib's compiled scripts name, and their `dependencies`;
- the workspace packages as their `package.json` and built `dist/` only;
- a flat tree, in which two versions of one package name are refused.

Every recipe that runs electron-builder runs it first: each `build-electron-*`
recipe, and `build-macos-electron-app`, which the release's macOS job calls.
`tests/electron_build_outputs_test.py` checks this for every Electron recipe
`release.yml` calls. electron-builder's `beforePack` hook
refuses to package without the compiled workflows and the staged packages
(`electron-app/scripts/check-ah-lib-runtime.mjs`), because electron-builder
skips a missing `extraResources` source silently.

The other formats in the table above, and the Nix-built macOS app
([Nix-Built macOS App](#nix-built-macos-app)), ship ah-lib's assets (`ah-lib/`
as tracked), but not yet `ah-lib/dist` or these packages. On them, `ah exec`
workflows need a checkout's ah-lib, given with `--ah-lib`. For the Nix-built
app that falls short of
[PKG-REQ5](#pkg-req5-the-shipped-macos-app-runs-on-electron-35-or-newer-so-it-can-run-the-workflows-itself-statusapproved)
(`issues/2026-11-20-the-nix-macos-app-ships-no-compiled-ah-lib-workflows.org`).

### Customization

Users can override the standard library for project-specific needs:

- `--ah-lib <PATH>`: **Fully replace** the standard library with a custom directory.
  Only files in `<PATH>` are available; the built-in library is ignored entirely.

- `--ah-lib-overlay <PATH>`: **Selectively patch** specific files. When a file is
  requested, the loader checks `<PATH>` first; if absent, it falls back to the built-in
  library. This allows overriding e.g. a single reviewer prompt without replacing
  everything.

Both flags are also available as configuration keys (`ah-lib.path`, `ah-lib.overlay-path`).
An explicit CLI or configuration base takes precedence over the packaged
`AH_LIB_DIR` and remains a full replacement. An overlay is always additive on
top of the selected base, whether that base is explicit, packaged, or embedded.

### Public Distribution

The ah-lib directory is published to the `agent-harbor/agent-harbor` public repository,
enabling users to fork and customize it. A forked ah-lib can be pointed to via `--ah-lib`
for full customization of review agents, skills, and agent prompts.

---

## Linux Packaging

### Package Hierarchy

Agent Harbor is one package on every platform: `agent-harbor` on Linux, the
`Agent Harbor.app` of the DMG and the Homebrew cask on macOS, and the MSI on
Windows. Each one carries the CLI core and the Electron app together
([PKG-REQ10](#pkg-req10-agent-harbor-is-one-package-and-a-name-and-version-identify-one-file-statusapproved)).
They are one package because the CLI's core workflows run in the app.
Browser automation (`ah agent ask-expert`, `ah browser`, `ah ask`, the cloud-agent
adapters, the browser step of `ah credentials`) runs in the Electron app's
automation host. On a Linux host without a display, that host runs inside a
headless `sway` session ([System Dependencies](#system-dependencies)). A CLI-only
package could not perform those workflows (operator decisions of 2026-04-24,
2026-11-20 and 2026-11-21, Zahary Karadjov).

On Linux, `agent-harbor` depends on two component packages, which it installs with
it:

```
agent-harbor              (CLI + Electron app + snapshot daemon + ah-lib)
├── agent-harbor-fs       (AgentHarborFS filesystem components)
│   └── fuse3
└── agent-harbor-ai-tools (codex, codex-acp, claude-code-acp)
```

Approved 2026-12-11, implemented 2026-12-11, ☐ not yet in a release ([The release key and its keyring package](#the-release-key-and-its-keyring-package)): a third component,
`agent-harbor-archive-keyring`, in the `.deb` and `.rpm` only, owns the release keys on a
host.

| Package                 | Contents                                                                                                                                                                                                                                                  | Use Case                                                                                                                                                               |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-harbor`          | `ah`, `oq`, `ah-mcp-connector`, `ah-background`, `ah-fs-snapshots-daemon`, `llm-api-proxy`, Appium, ah-lib, the Electron app, the snapshot daemon's systemd units (OpenRC service in the `.apk`), the approval polkit action, the desktop entry and icons | Agent Harbor. The package every route installs                                                                                                                         |
| `agent-harbor-fs`       | `agentharborfs-fuse`, `agentharborfs-daemon`, AgentHarborFS interpose shim                                                                                                                                                                                | A component of `agent-harbor`, at the same version. Installable alone (`apt install agent-harbor-fs`) for filesystem mounts only. The install script does not offer it |
| `agent-harbor-ai-tools` | `codex`, `codex-acp`, `claude-code-acp`                                                                                                                                                                                                                   | A component of `agent-harbor`, at the same version                                                                                                                     |

`agent-harbor-cli`, the CLI-only package published up to v0.6.17 and offered by the
install script as a variant, is retired: the release no longer builds it, and the
repositories no longer carry it. It had no users, so it is removed at once, with no
transitional package (operator decision 2026-11-21, Zahary Karadjov: "since
agent-harbor-cli has no users, it can be removed right away").

`agent-harbor` is built by nFPM in every format
([2. Native Packages via nfpm](#2-native-packages-via-nfpm)). It is the
only package with that name. electron-builder builds no Linux `.deb` or `.rpm`; its
only Linux output is the AppImage (REQ-IM4). `agent-harbor` carries
electron-builder's unpacked app (`linux-unpacked`) and installs the desktop
integration itself:

- the desktop entry and its icons;
- `/usr/bin/agent-harbor-gui`;
- a `chrome-sandbox` mode that suits the host;
- the desktop and MIME databases;
- an AppArmor profile where AppArmor restricts unprivileged user namespaces.

No two packages own the same path, and no relation between them is unversioned.
`agent-harbor` depends on `agent-harbor-fs` and `agent-harbor-ai-tools` of its own
version instead of carrying their files. The relations that move a host from an
earlier package are in [Linux Package Repositories](#linux-package-repositories).
`tests/nfpm_package_relations_test.py` reads them back from all four formats, and,
with `AH_NFPM_RELATIONS_CONTAINER_TEST=1`, upgrades through them with the real
package managers.

`ah` itself is a static executable and needs neither the Electron app nor its
libraries to start. A command that needs the automation host fails with a message
that names what is missing: the app, a library, or `sway` on a host without a
display. `ah health` lists the same.

### System Dependencies

The `agent-harbor` package declares its system dependencies in three tiers. The
CLI core and the Electron app's own libraries are hard dependencies, so the
automation host can start wherever the package installs. The desktop-automation
stack is a soft dependency: it is installed by default where the format has
recommendations (APT, DNF), and `--no-install-recommends` (or
`install_weak_deps=False`) leaves it out on a host that runs no desktop sessions.

| Dependency                                                                                            | Type                             | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ----------------------------------------------------------------------------------------------------- | -------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `fuse3`                                                                                               | Hard (through `agent-harbor-fs`) | FUSE filesystem support                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `tmux`                                                                                                | Hard                             | Terminal multiplexer, required for `ah` session management                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Electron runtime libraries                                                                            | Hard (not in the `.apk`)         | The libraries the bundled Electron executable links: GTK 3, ATK and AT-SPI, NSS and NSPR, CUPS, ALSA, D-Bus, DRM and GBM, Pango and Cairo, libX11, libxcb, libXcomposite, libXdamage, libXext, libXfixes, libXrandr, libxkbcommon, expat and udev. They are needed even with no display, because they are link-time dependencies. Declared under each format's names: Debian names with the `t64` alternative (`libgtk-3-0t64 \| libgtk-3-0`), RPM soname capabilities (`libgtk-3.so.0()(64bit)`), Arch names (`gtk3`, `nss`, `alsa-lib`, …). Electron itself is bundled and is not a dependency                                                       |
| `appium`                                                                                              | Bundled                          | Desktop and mobile automation server for computer-use. Nix bundles the pinned npm payload; the native packages stage it as versioned package data                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `sway`                                                                                                | Soft (hard on Arch)              | Headless Wayland compositor. It hosts the browser automation host on a host without a display, and the desktop automation sessions. Without it, browser automation needs a desktop session, and desktop automation is unavailable                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `wtype`, `at-spi2-core`, `dbus` (`dbus-tools` on RPM)                                                 | Soft (hard on Arch)              | Input and accessibility bus for managed desktop sessions                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `grim`, `wf-recorder`, `ffmpeg` (`ffmpeg-free` on RPM), `tesseract-ocr` (`tesseract` on RPM and Arch) | Soft (hard on Arch)              | Screenshots, recording, capture and OCR for desktop sessions (`ah desktop record*`, desktop inspection)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `nodejs`                                                                                              | Soft (hard on Arch)              | claude-code-acp and MCP servers. The bundled Electron app does not use it                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `chromium`                                                                                            | Soft (hard on Arch)              | A real system Chromium, which `--browser chromium` and interactive login surfaces drive. Otherwise the bundled Electron app is the browser. Not recommended on Ubuntu (operator decision H3 (a), Zahary Karadjov, 2026-11-25): Ubuntu 24.04's `chromium` is only the unversioned Provides of the snap transitional `chromium-browser`, which pulls in `snapd`. The one `.deb` therefore recommends `chromium (>= 1)`, which only Debian's real package satisfies ([Debian Policy § 7.5](https://www.debian.org/doc/debian-policy/ch-relationships.html#virtual-packages-provides)); on Ubuntu, `--browser chromium` needs a Chromium the user installs |
| `xdg-utils`, `libsecret`, `libnotify`, `libappindicator`                                              | Soft                             | Desktop integration of the GUI (open-URL, keyring, notifications, tray)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `zellij`, `screen`                                                                                    | Soft                             | Alternative multiplexers, used when available                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| GUI test tools                                                                                        | Soft                             | Xvfb, mesa, wl-screenrec, for test recording                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |

On Arch, the rows marked "hard on Arch" are hard, and the other soft dependencies are
optional dependencies (`optdepend`) under their Arch names: nFPM writes one for each
`recommends:`, as one rule for every format (operator decision, Zahary Karadjov,
2026-12-10). The `.apk` declares neither
the Electron libraries nor the desktop stack. The bundled Electron is a glibc build and
does not run on musl, so on Alpine `ah` reports browser automation and the GUI as
unsupported.

**`agent-harbor-ai-tools`** declares two system dependencies, both for the bundled Codex.
`bubblewrap` is hard: Codex runs its own command sandbox with it. `ripgrep` is soft in
every format, as one rule for all of them (operator decision, Zahary Karadjov,
2026-12-10): a hard dependency made the package uninstallable on RHEL 9 and its rebuilds
(Rocky Linux, AlmaLinux, CentOS Stream), which ship `ripgrep` only in EPEL, and the install
script does not enable EPEL.

| Format         | Declared as           | Installed by default                                                       |
| -------------- | --------------------- | -------------------------------------------------------------------------- |
| `.deb`         | `Recommends: ripgrep` | Yes: APT installs recommendations unless told not to                       |
| `.rpm`         | `Recommends: ripgrep` | Where a repository provides it (Fedora); not on RHEL 9 without EPEL        |
| `.pkg.tar.zst` | `optdepend = ripgrep` | No: pacman lists optional dependencies after the install and installs none |
| `.apk`         | nothing               | No: apk has no weak dependencies                                           |

nFPM writes an Arch `optdepend` for each `recommends:` and `suggests:` from v2.48.0
([nfpm#1131](https://github.com/goreleaser/nfpm/pull/1131)). nixpkgs provides 2.46.3, so
`nix/devshell.nix` applies that upstream fix to it, beside the APK fix it already
carries, until nixpkgs provides a release with both.

Without `rg` nothing fails:

- Codex itself calls `rg` only to search its own session history, and searches the files
  itself when `rg` is missing. The commands Codex's model runs prefer `rg`, and Codex's
  instructions to the model say to use other tools (`grep`, `find`) when `rg` is not
  found; those searches are slower on a large tree.
- The user is told twice, each time with the fix for the host's distribution: the install
  script prints a note after it installs the packages when `rg` is not on `PATH`, and
  `ah health` adds the same note to its Codex entry while Codex is installed and `rg` is
  not on `PATH`. The fix it names is `apt-get install ripgrep` on Debian and Ubuntu,
  `dnf install ripgrep` on Fedora, enabling EPEL and then `dnf install ripgrep` on RHEL 9
  and its rebuilds, `pacman -S ripgrep` on Arch and `apk add ripgrep` on Alpine, and
  "install ripgrep" elsewhere.

_Approved 2026-12-10 by ZK (ripgrep soft everywhere; recommends as Arch optdepends)._
Implemented 2026-12-10: the package relations and the nFPM fix
(`tests/nfpm_package_relations_test.py`), the install script's note
(`tests/install-script-verify-test`) and `ah health`'s note (`ripgrep_note` in
`crates/ah-cli/src/health/agents/codex.rs`). ☐ Not yet in a release.

A headless host that will not run browser or desktop automation installs the CLI
without the desktop stack with `apt-get install --no-install-recommends agent-harbor`
or `dnf install --setopt=install_weak_deps=False agent-harbor`. It still receives
the Electron libraries (186 MB on Debian 12, 351 MB on Ubuntu 24.04, measured
2026-11-21), so it can still run browser automation inside a desktop session.

See the [Dependency Model](#dependency-model) section above for how hard and soft
dependencies map to package metadata across formats.

The KDE `selenium-webdriver-at-spi` runtime is also required for Linux accessibility-tree
automation. Nix and self-contained Nix-bundled packages include the pinned runtime and
its Python/GTK/Qt closure directly. Lightweight native packages must not copy the Nix
closure into `/usr/lib/agent-harbor`, because the wrapped binaries contain absolute
`/nix/store` references; they instead ship Appium and declare the distro-provided desktop
dependencies while the native `selenium-webdriver-at-spi` package remains a follow-up
artifact.

**`ah-fs-snapshots-daemon`:** This daemon is **required on all platforms** for sandbox
functionality. It runs as a privileged service (root) and handles chroot-based isolation,
privilege dropping, Seatbelt policy application (macOS), and PTY forwarding.

- **Linux**: Part of `agent-harbor` package; installed as systemd unit; also handles
  ZFS/Btrfs snapshot management for filesystem-based isolation.
- **macOS**: Bundled in app Resources; installed as LaunchDaemon; essential for chroot
  operations which require root privileges. See Local-Sandboxing-on-macOS.md §10.0.

**`sandbox-tools` on Linux:** Not needed. The `sandbox-tools` package exists solely to work
around macOS SIP restrictions on `DYLD_INSERT_LIBRARIES`. On Linux, `LD_PRELOAD` works on
all binaries without restriction, so interpose shims function with the standard system tools.

### Distribution Formats

Linux binaries are distributed through two parallel approaches, each optimized for
different trade-offs:

#### 1. Nix Bundler Packages (`agent-harbor-fs` only, about 23 MB)

Generated via [NixOS/bundlers](https://github.com/NixOS/bundlers). Each package
includes the entire Nix closure — all dependencies are bundled from `/nix/store`.

- Package: `agent-harbor-fs` only, as a `.deb` and an `.rpm` (23,192,588 and
  23,322,916 bytes in v0.6.17). The release bundles no other package and no
  AppImage. Up to v0.6.17 it also bundled the whole `agent-harbor` package, as a
  `.deb` (2,201,490,992 bytes in v0.6.17), an `.rpm` (3,261,151,475 bytes) and,
  with [nix-appimage](https://github.com/ralismark/nix-appimage), an AppImage
  (3,191,782,216 bytes). All three were over GitHub's 2 GiB per-asset limit, so
  the publish job removed them from every release, and the repositories take no
  Nix-bundler package (next bullet), so no channel ever carried them. The
  operator decided on 2026-11-18 (Zahary Karadjov) to stop building them. On
  Linux the full suite is the lightweight `agent-harbor` package (2 below), the
  AppImage is the Electron one ([The AppImage runtime and the electron-builder
  toolset](#the-appimage-runtime-and-the-electron-builder-toolset)), and the CLI
  without a package manager or root is the portable or musl-static tarball (3 and
  4 below).
- The bundler links only the package's `mainProgram`, `/bin/agentharborfs-fuse`.
  `scripts/bundle-linux-package.sh` repacks the `.deb` (dpkg-deb) and the `.rpm`
  (rpm2cpio, cpio and fpm) to link `/bin/agentharborfs-daemon` beside it, into
  the same bundled store path, so both formats put on PATH the two executables
  the lightweight `agent-harbor-fs` installs in `/usr/bin`
  (`tests/bundle_linux_package_test.py`).
- Named `<package>-nix_<ver>_<arch>.deb` and `<package>-nix-<ver>-<rel>.<arch>.rpm`
  (`scripts/collect-linux-artifacts.sh` renames the bundler's output, which uses a
  placeholder version `1.0`). They are release assets only and are never input to
  the APT, YUM, Arch or Alpine repositories: a placeholder `1.0` outranks every
  `0.x` release, so one stray file there makes `apt install agent-harbor-fs` install
  the bundle ([Observed state](#observed-state-2026-11-13), APT and YUM).
- Pro: zero external dependencies — works on any Linux regardless of system packages
- Con: about five times the lightweight `agent-harbor-fs` (4,937,450 bytes as a
  `.deb` in v0.6.17), because the full Nix closure is embedded

#### 2. Native Packages via nfpm

Generated via [nfpm](https://nfpm.goreleaser.com/) using portable binaries (patchelf'd
with bundled libs) or musl static binaries. These declare system dependencies like `fuse3`.

- Formats: `.deb`, `.rpm`, `.pkg.tar.zst` (Arch), `.apk` (Alpine)
- Build channel: from `AH_BUILD_CHANNEL`, which the release sets to `release`. With `release`,
  the channel-bearing payloads (`ah`, `ah-fs-snapshots-daemon`, `llm-api-proxy`) are the
  `*-portable-release` flake outputs; `oq`, `ah-mcp-connector`, the AgentHarborFS binaries and
  the AI tools have no channel
  ([Local-State-Channels.md § Build channels](Local-State-Channels.md#build-channels)).
- Pro: uses standard system package conventions and the distribution's shared libraries
- Con: portable variants need a glibc at the floor of [§ Supported Linux systems](#supported-linux-systems) or newer; musl static works everywhere
- Size (v0.6.17, `.deb`): `agent-harbor` 359 MB, 1.14 GB installed;
  `agent-harbor-ai-tools` 221 MB, 0.81 GB installed; `agent-harbor-fs` 4.9 MB, 16 MB
  installed. With the BPP-M2p size follow-ups below (one copy of the CLI, a stripped `ah`,
  locales pruned to en-US), `agent-harbor` built from v0.6.17's payloads is 243 MB, 0.75 GB
  installed.
- Config files: `packaging/nfpm/agent-harbor.yaml`, `agent-harbor-fs.yaml`, `agent-harbor-ai-tools.yaml`
- Release check: before anything uploads them, the Linux packages job runs
  `just check-nfpm-packages dist --ah-channel=release` (`scripts/check_nfpm_packages.py`) on the
  twelve packages it built. The check refuses the release in any of these cases:
  - a package is missing in one format, or present twice;
  - one format installs other paths or modes than the others, apart from the entries a config
    restricts to one packager (the `.apk`'s OpenRC service);
  - `agent-harbor` lacks `/usr/bin/ah`, `/usr/bin/oq` or the Electron app
    (`opt/agent-harbor/electron/agent-harbor-gui` under `/usr/lib/agent-harbor/pkg/<version>/`),
    or any `/usr/bin` entry lacks its payload under `/usr/lib/agent-harbor/pkg/<version>/bin/`;
  - the Electron app in `agent-harbor` has no `resources/cli/ah`, or carries one of the
    package's own `bin/` payloads in `resources/cli/` as anything but a relative link that
    resolves to that payload (see "One copy of the CLI" below);
  - two packages install the same path, or a package other than `agent-harbor`,
    `agent-harbor-fs` and `agent-harbor-ai-tools` is present;
  - an Arch package or `.apk` has an install hook but no identical upgrade hook. pacman runs only
    `post_upgrade()` on an upgrade and apk only `.post-upgrade`, so the new version would never be
    activated ([Package Script Rules](#package-script-rules));
  - the packaged `ah --version` does not report `channel release`;
  - the packaged `ah` still has a symbol table (`.symtab` and its string table) or debug sections
    (`--stripped-ah`).
- One copy of the CLI (BPP-M2p size follow-up, approved with the milestone): the Electron app
  that electron-builder builds carries the CLI in `resources/cli/` (`ah`,
  `ah-fs-snapshots-daemon`, `llm-api-proxy`, `oq`, `ah-mcp-connector`), and `agent-harbor`
  carries the same binaries, from the same Nix derivations, in its payload's `bin/`. In
  `agent-harbor` each of the app's copies of a `bin/` payload is a relative link to
  `../../../../../bin/<name>` (`scripts/stage-nfpm-electron-tree.sh`, run by
  `scripts/build-lightweight-packages.sh` on a copy of the tree). The link holds in the
  package-source directory and in every activated copy, which activation makes with `cp -a`.
  The AppImage, DMG and MSI keep their own copy: they have no payload `bin/` beside the app. The
  release's check that the packages carry the Electron x64 app it built
  (`scripts/electron-linux-app-artifact.py verify-unified`) reads a link that leaves the app as
  the package file it resolves to, so it passes only when the payload's binaries have the bytes
  the app was built with. `ah` started by the app runs as `<payload>/bin/ah`, the same file as
  the `ah` on `PATH`.
- Stripped `ah` (BPP-M2p size follow-up): the `ah-portable` and `ah-portable-release` outputs
  strip the symbol table (`strip --strip-all`), so every package that ships them (the nFPM
  packages, the Electron app's `resources/cli/`, the portable tarball) carries the stripped
  binary. The release profile writes no DWARF, so the symbol table is all a strip removes;
  panic backtraces show addresses only. No separate debug-symbol artifact is published: the
  unstripped binary of a release is rebuilt from its commit as `ah-musl-release`.

#### 3. Portable Tarballs

A `.tar.gz` per architecture (x86_64, aarch64) — extract anywhere and run. Every
executable in it is a static musl build ([§ 4](#4-musl-static-binaries)) except two
objects that run against the host's glibc: `agentharborfs-daemon`, whose ELF interpreter
is set to the system dynamic linker and whose RPATH is removed, and
`libagentharborfs_interpose_shim.so`, which is preloaded into the host's own processes
and so must use their C library. The tarball bundles no shared library of its own.

**glibc floor.** The portable tarball supports any distribution whose glibc is at least
the floor of [§ Supported Linux systems](#supported-linux-systems). The release reads
the `GLIBC_*` symbol versions every dynamically linked ELF object in the tarball
requires (`objdump -T`) and fails when one is newer than the floor, so the two
glibc-linked objects are built against a C library no newer than the floor. The
release also runs `ah`, `agentharborfs-daemon` and a command under the interpose shim
on the oldest supported distribution, not only `--version` on a current one.

```
agent-harbor-portable-<version>-x86_64-linux.tar.gz
  agent-harbor-portable-x86_64-linux/
    bin/ah
    bin/oq                       # bundled oq (static musl), beside ah
    bin/ah-mcp-connector         # built-in SaaS connector server (static musl), beside ah
    bin/agentharborfs-fuse
    bin/agentharborfs-daemon
    bin/ah-fs-snapshots-daemon
    bin/llm-api-proxy            # capture proxy (static musl), beside ah
    lib/libagentharborfs_interpose_shim.so
    share/ah-lib/
    share/polkit-1/actions/org.agentharbor.approval.policy  # approval polkit action (APR-REQ6)
```

The release checks this layout for both architectures with
`scripts/verify-portable-linux-tarball-contents.sh` (run by
`just verify-portable-linux-tarballs`, and in the aarch64 job by
`just verify-portable-linux-tarball-contents`): every entry listed above must be
present, and the
polkit action must be byte-identical to
`packaging/linux/polkit/org.agentharbor.approval.policy` (the file the native
packages install), readable by all, in directories all can list, because the polkit
daemon reads it as its own unprivileged user. The `agent-harbor/nixpkgs` package
repackages the x86_64 tarball and installs `oq`, `ah-mcp-connector`,
`llm-api-proxy` and the polkit action from it.

#### 4. Musl Static Binaries

Fully static binaries linked against [musl libc](https://musl.libc.org/). Zero external
dependencies — works on _any_ Linux including Alpine (musl-based) and distributions
older than the glibc floor of [§ Supported Linux systems](#supported-linux-systems)
(RHEL 8, CentOS 7).

Built via `pkgsStatic` in Nix with `CARGO_BUILD_TARGET` set to the musl target of the
package's architecture (`x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl`).

### Supported Linux systems

The portable tarball runs on x86_64 and aarch64 Linux, the musl static tarball on x86_64.
The static musl executables have no C library requirement. The glibc-linked objects of the
portable tarball ([§ 3](#3-portable-tarballs)) require the glibc of the
[Linux binary compatibility floor](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/linux-binary-compatibility.md),
which every Linux binary the organisation distributes follows. A system older than the
floor (RHEL 8, for example) takes the musl static tarball, which carries `ah`, `oq` and
`ah-mcp-connector` and no AgentHarborFS.

### Why Self-Contained Packages

Nix-built binaries cannot run on standard Linux systems as-is because:

1. **Hardcoded ELF interpreter paths** — Nix binaries reference
   `/nix/store/<hash>-glibc-2.42/lib/ld-linux-x86-64.so.2`, which doesn't exist
   on non-NixOS systems.

2. **glibc version mismatches** — NixOS unstable uses glibc 2.42, while Ubuntu 20.04
   ships glibc 2.31. Symbols from newer glibc versions (`GLIBC_2.39` etc.) cause
   runtime `GLIBC_xxx not found` failures.

3. **RPATH references** — Shared library paths point into `/nix/store`.

The three portable approaches solve this differently:

- **Patchelf**: rewrites the interpreter and RPATH to use system paths, for the two
  portable-tarball objects that must use the host's glibc
- **Musl static**: eliminates dynamic linking entirely
- **Nix bundler**: embeds the entire Nix store closure into the package

### Linux Package Repositories

| Repository          | Format         | URL                             | Status      |
| ------------------- | -------------- | ------------------------------- | ----------- |
| APT (Debian/Ubuntu) | `.deb`         | `https://apt.agent-harbor.com`  | Implemented |
| YUM (Fedora/RHEL)   | `.rpm`         | `https://yum.agent-harbor.com`  | Implemented |
| Arch (pacman)       | `.pkg.tar.zst` | `https://arch.agent-harbor.com` | Implemented |
| Alpine (apk)        | `.apk`         | `https://apk.agent-harbor.com`  | Implemented |

All repositories are static files hosted on Cloudflare R2 (zero egress fees, global CDN).
The root URL of the Arch and Alpine repositories is not a page and answers 404; the index
files that clients and probes read are listed in
[Public Release Channels](#public-release-channels). Packages are GPG-signed: APT through
its signed `Release` file, YUM through its signed metadata and a signature on each `.rpm`
([RPM package signatures](#rpm-package-signatures)). Alpine uses
RSA keys (not GPG) per apk conventions. The release workflow currently builds the Arch and
Alpine repositories unsigned (see [Observed state](#observed-state-2026-11-13)); approved 2026-12-11, ☐ not implemented:
both are signed ([Signed Arch and Alpine repositories](#signed-arch-and-alpine-repositories)).

The repositories are built from the nFPM packages only (`packaging/nfpm/*.yaml`),
with at most one file per format, package name and architecture, so a name and a
version identify one package. Up to v0.6.17 the release also fed electron-builder's
Linux `.deb` and `.rpm` into the repositories. They were also named `agent-harbor`,
so the YUM repository served two different `agent-harbor` 0.6.17-1 x86_64 packages,
one of them without `/usr/bin/ah`.

Before any repository is built, from a new build or a republish,
`build-and-upload-repos` runs `scripts/check-repo-package-names.py`. It reads each
package's own header, not its file name: `dpkg-deb -f`, `rpm -qp`, and the
`.PKGINFO` of Arch and `.apk` packages. It refuses:

- two files with the same format, name and architecture;
- a name that no `packaging/nfpm/*.yaml` declares (so a retired `agent-harbor-cli`
  is refused);
- a file whose name does not begin with its header name.

_Approved 2026-12-11 by ZK (remove old package relations)._ It replaces the table of
relations to earlier packages. ✓ Implemented (`packaging/nfpm/`, `tests/nfpm_package_relations_test.py`). No
package declares a relation to a package Agent Harbor no longer builds: no `Replaces:`,
`Breaks:`, `Conflicts:` or `Obsoletes:` naming `agent-harbor-cli` or `agent-harbor-gui`,
and no `agent-harbor-fs` `Replaces:`/`Breaks: agent-harbor (<< …)` for the files
`agent-harbor` carried before BPP-M2p. Those relations existed only to upgrade hosts that
had installed the earlier packages, and Agent Harbor had not shipped to end users
(operator decision, 2026-12-11: remove them, including the `agent-harbor-cli` conflict
kept on 2026-11-21).

`tests/nfpm_package_relations_test.py` checks, in every format, that the only relations
are the dependencies between the current packages. A development machine that still has
`agent-harbor-cli` or `agent-harbor-gui` removes it by hand before installing
`agent-harbor`, as the developer documentation says.

#### RPM package signatures

_Approved 2026-12-10 by ZK (RPM package signatures)._ Corrected after approval, and
accepted by the operator the same day: the repository job does not run in a dry run, so CI
exercises the signing step through `just test-yum-repo-rpm-signing` (the approved text
said a dry run signs). Implemented 2026-12-10;
☐ not yet in a release, so [the published RPMs still carry no signature](../issues/2026-11-19-the-installers-dnf-and-yum-path-requires-package-signatures-that-the-published-rpms-do-not-carry.org).

Every `.rpm` the YUM repository serves carries an OpenPGP signature of its own, made with
the release key: the key that signs `repodata/repomd.xml`, one of the keys in
`packaging/keys/` that the repository serves as `agent-harbor-archive-keyring.asc`
([The release key and its keyring package](#the-release-key-and-its-keyring-package)). A
DNF or YUM client therefore checks the metadata (`repo_gpgcheck=1`) and each package
(`gpgcheck=1`) against the keys of the keyring package's file. DNF refuses an unsigned
package under `gpgcheck=1`
([dnf.conf(5)](https://dnf.readthedocs.io/en/latest/conf_ref.html)).

- `build-and-upload-repos` signs each `.rpm` with `rpmsign --addsign`, with `%_gpg_name`
  set to `GPG_KEY_ID` and SHA-256 as the digest (`%_gpg_digest_algo sha256`), because
  RHEL 9 rejects SHA-1 signatures. It signs after `scripts/check-repo-package-names.py`
  and before the repository metadata is built, so the checksums in `primary.xml` are
  those of the signed files. A republish signs the release's packages the same way. CI
  signs a real nFPM package with a throwaway key through the same scripts
  (`just test-yum-repo-rpm-signing`), and a dry run signs with the release key itself
  ([The release key and its keyring package](#the-release-key-and-its-keyring-package)).
- Before anything is uploaded, the job checks every `.rpm` against an RPM database that
  holds only the keyring built from `packaging/keys/` (`scripts/check-rpm-signatures.sh`
  with the served `agent-harbor-archive-keyring.asc`), and stops the release on a package
  whose signature is missing or does not verify. `rpmkeys -K` alone passes an
  unsigned package ("digests OK", exit 0), so the check requires "signatures OK".
- The install script ([Native Installation Flow](#native-installation-flow), step 4), the
  published `agent-harbor.repo` and the release's YUM check (`scripts/verify-yum-repo.sh`)
  all set `gpgcheck=1` and `repo_gpgcheck=1` with
  `gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor`, the keyring package's file,
  so the check installs with the configuration users get.
- Signing the RPMs adds no key. The job signs with the key it already imports
  (`GPG_SIGNING_KEY`, `GPG_PASSPHRASE`, `GPG_KEY_ID`), and refuses to sign unless that
  key is in `packaging/keys/`. Until 2026-12-11 that was the previous release key,
  `49A05F0A96A838FA15CA27831E1251FF0C8CD19D`, held only in this repository's secrets.
  infra's `release-gpg-key-mint` has minted its successor and sealed it with agenix
  (infra, `release-gpg-signing` in the governance root's secret inventory). The next
  release signs with it alone
  ([The release key and its keyring package](#the-release-key-and-its-keyring-package);
  approved 2026-12-11, implemented 2026-12-11).

#### The release key and its keyring package

_Approved 2026-12-11 by ZK (keyring clean switch; guideline amendment)._ It replaces the
text approved earlier the same day (_Approved 2026-12-11 by ZK (release key rotation via
archive-keyring package)._). That text had a
release K, a 60-day overlap and migration paths for installed hosts. The operator
clarified that there are no end users to carry over, so the move is a clean switch that
follows [Package Repository Signing Keys][mdg-keys] with nothing kept for earlier
installs. Implemented 2026-12-11 in this repository; ☐ not yet in a release, and ☐ the
release refuses to sign until infra points the `GPG_*` placements at the sealed key
([issue](../issues/2026-12-10-the-release-signing-key-must-move-to-the-agenix-sealed-key-with-a-transition-because-installed-hosts-trust-only-the-previous-key.org)).

[mdg-keys]: https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/package-repository-keys.md

From the next release, infra's agenix-sealed key signs everything the APT and YUM
repositories serve: `InRelease`, `Release.gpg`, `repodata/repomd.xml.asc` and each
`.rpm`. The previous key (`49A05F0A…`, held only in this repository's `GPG_*` secrets)
stops being used, and no host is moved off it. The infra change that points the
`GPG_*` placements at the sealed key also corrects the `release-gpg-signing` note that
said the previous key had no apt users.

**The Linux signing window.** The release key is on the runner only while
`scripts/build-signed-linux-repos.sh` signs the APT and YUM repositories, in a GnuPG home
of its own, and is removed when the script ends, also when signing fails; the next step
removes it if the script was killed. The script signs nothing unless the key in the release secrets is one `packaging/keys/` names;
it then reports the expected and the found fingerprint. A dry run runs the same step with
the same secrets on its own packages (`verify-linux-repo-signing`), installs them from the
signed repositories, uploads nothing and deletes them, so a dry run fails when the release
could not sign. Verified by `tests/linux_repo_signing_contract.py` and
`tests/build-signed-linux-repos-test`.

##### `agent-harbor-archive-keyring`

The keyring package owns the release key on a host. No maintainer script of any package
writes a keyring, a `signed-by=` line or a `gpgkey=` line.

| Format | Files                                                                                                                       |
| ------ | --------------------------------------------------------------------------------------------------------------------------- |
| `.deb` | `/usr/share/keyrings/agent-harbor-archive-keyring.pgp`, a binary OpenPGP keyring                                            |
| `.rpm` | `/etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor`, the key armoured, as a plain file (not `%config`), so each upgrade replaces it |

- **Trusted keys.** The public keys are committed under `packaging/keys/`, one file per
  key. The package carries exactly those keys, and the release job refuses to sign with
  a key that isn't among them.
  - Each file is the key armoured, named by its fingerprint:
    `packaging/keys/<40 upper-case hex digits>.asc`. Its only key today is infra's sealed
    release key, `A5369D358049F91F16004FC3C50BA8F784E3AC24`, copied verbatim from infra
    `keys/agent-harbor-release-signing-key.asc`. Nothing else may be in the directory.
  - `scripts/archive_keyring.py` reads the directory and refuses a file whose name is not
    the fingerprint of the one key it holds. From the directory it builds the binary
    keyring (the `.deb`'s file and the served `.pgp`) and the armoured keyring (the
    `.rpm`'s file and the served `.asc`), deterministically, without GnuPG, and the
    fingerprint list the install script pins.
  - `build-apt-repo.sh` and `build-yum-repo.sh` take the directory as `--keys-dir`
    (default `packaging/keys`). They resolve the primary fingerprint of the key
    `GPG_KEY_ID` names and refuse to sign unless it is in the directory.
- **In the hierarchy.** `agent-harbor` depends on
  `agent-harbor-archive-keyring (= <version>)` in the `.deb` and `.rpm`, like its other
  components. `packaging/nfpm/agent-harbor-archive-keyring.yaml` builds it at the release
  version, as `Architecture: all` and `noarch`, in those two formats only.
  `scripts/check-repo-package-names.py` accepts it because an nFPM configuration declares
  it. It is a component, so PKG-REQ10 is unaffected.
- **Served keyring.** The repository roots serve the same keys as
  `agent-harbor-archive-keyring.pgp` (binary) and `agent-harbor-archive-keyring.asc`
  (armoured), the names the guideline gives. They replace `gpg-key.asc`. Both roots
  serve both files.
- **Arch and Alpine** have their own keyring packages
  ([Signed Arch and Alpine repositories](#signed-arch-and-alpine-repositories), approved 2026-12-11, ☐ not implemented).

##### The install script

[Native Installation Flow](#native-installation-flow), steps 4 and 5, become:

- **The pinned list and its check.** `scripts/bundle-install-script.sh` writes the
  fingerprints of `packaging/keys/` into the bundle as a constant
  (`ARCHIVE_KEYRING_FINGERPRINTS`); `--keys-dir` bundles another directory's, which is how
  a test pins its throwaway key. The bundle reads no environment variable for it. Run
  from the source tree, the script takes the key files' names. The script lists the
  primary-key fingerprints of the downloaded keyring with `gpg --show-keys` in a
  throwaway GnuPG home, so nothing is imported anywhere. It refuses the keyring when gpg
  cannot read it, when it holds no key, and when it holds any key not in the list, and
  nothing has been written by then. The check needs gpg on the client: step 3 installs it
  where it is missing. A SHA-256 pin of the served file (the guideline's other choice)
  would need no gpg, but it ties the bundle to one file's bytes, so every change of
  the served file, even its armour, would need a new bundle.
- **APT.**
  - It downloads `${APT_REPO_URL}/agent-harbor-archive-keyring.pgp`, and refuses it
    unless every key in it is in the script's pinned fingerprint list, which is
    generated from `packaging/keys/`.
  - It writes the keyring to `/usr/share/keyrings/agent-harbor-archive-keyring.pgp`,
    but only while no package owns that path. A re-run never writes through the
    package's file.
  - `/etc/apt/sources.list.d/agent-harbor.list` holds
    `deb [signed-by=/usr/share/keyrings/agent-harbor-archive-keyring.pgp] ${APT_REPO_URL} stable main`.
  - It runs `apt-get install -y agent-harbor-archive-keyring agent-harbor tmux`. A package
    installed by name is never autoremoved.
- **DNF/YUM.**
  - It downloads `${YUM_REPO_URL}/agent-harbor-archive-keyring.asc` with the same
    fingerprint check.
  - While no package owns `/etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor`, it writes the key
    there.
  - `/etc/yum.repos.d/agent-harbor.repo` has
    `gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor`, `gpgcheck=1` and
    `repo_gpgcheck=1`.
  - It runs `dnf install -y agent-harbor-archive-keyring agent-harbor tmux`. No
    `rpm --import`: DNF imports the key from the `gpgkey=` file when it first needs it,
    which `-y` confirms.
- **Verify** (step 6). `dpkg-query -S /usr/share/keyrings/agent-harbor-archive-keyring.pgp`
  or `rpm -qf /etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor` names
  `agent-harbor-archive-keyring`.
- There is no unsigned path for APT and DNF/YUM. `SKIP_GPG_CHECK` applies to the Arch and
  Alpine repositories only, which are not signed yet.

##### Checks

- `tests/nfpm_package_relations_test.py` reads back the keyring package's files and
  `agent-harbor`'s versioned dependency on it, in the `.deb` and `.rpm`, and checks that
  neither appears in the Arch or `.apk` packages.
- The release job's signature checks (`scripts/check-rpm-signatures.sh`, and the
  `InRelease` and `repomd.xml.asc` verification) run against the keyring built from
  `packaging/keys/`, not against the signing key's own export.
- The install script's container tests (debian:12, ubuntu:22.04, ubuntu:24.04,
  rockylinux:9, fedora) install from a repository signed with a throwaway key whose
  fingerprint the test pins. Afterwards, `apt update` and `dnf makecache` verify through
  the keyring package's file, and the package owns that file.
  - `scripts/build-test-repos.sh` generates the key at test time, signs the APT and YUM
    test repositories with it, writes its public half to `<output>/keys/`, and replaces
    the keyring packages with ones built from that directory. CI's `verify-install-script`
    bundles with `--keys-dir <output>/keys`. `apt-get update` is also run with the
    package's file moved away, and must then fail.
  - `just test-install-script-signed-repos` runs the same harness on packages with
    stand-in payloads, on a host without the release build.
- The install script refuses a served keyring that holds a key outside its pinned list:
  the same test, and the faked-host unit tests (`tests/install-script-native-routes-test`).
- `tests/archive_keyring_test.py` checks the committed key, the builder against
  `gpg --show-keys` and `gpgv`, and each refusal. `tests/yum-repo-rpm-signing-test` checks
  that both repository builds refuse a key outside the keys directory and serve its keyring.

##### A later rotation

Once there are installed hosts, a key change follows the guideline's three releases.
In K, `packaging/keys/` gains the new key, and the keyring package installs both while
signing is unchanged. In N, both keys sign the metadata for at least 60 days; each
`.rpm` keeps one signature. In N+1, the new key alone signs, and the old key leaves
`packaging/keys/`. infra renders the second key's secrets for the overlap.

#### Signed Arch and Alpine repositories

_Approved 2026-12-11 by ZK (signed Arch and Alpine repositories)._ The operator decided on 2026-12-11 to sign both
repositories, with no `TrustAll` and no `--allow-untrusted` anywhere. It follows the
guideline's pacman and apk section, [Package Repository Signing Keys][mdg-keys] §4
(approved the same day). ☐ Not implemented.

| Repository | Signed with                                                                                                                                                                                         | Keyring package                                                                                                                                                                                                         |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Arch       | the release key: each package has a detached `.sig`; the database is signed with `repo-add --sign`, and `agent-harbor.db.sig` and `agent-harbor.files.sig` are real files in each `$arch` directory | `agent-harbor-keyring`: `/usr/share/pacman/keyrings/agent-harbor.gpg`, `agent-harbor-trusted` and `agent-harbor-revoked`, built from `packaging/keys/`; its install scriptlet runs `pacman-key --populate agent-harbor` |
| Alpine     | an RSA 4096 key sealed in infra (`release-apk-signing`): `abuild-sign -t RSA256` on `APKINDEX.tar.gz` and on each package                                                                           | `agent-harbor-keys`: `/etc/apk/keys/<keyname>.rsa.pub`, from `packaging/keys/apk/`                                                                                                                                      |

- Both keyring packages are built at the release version, like the `.deb` and `.rpm`
  one, and `agent-harbor` depends on them at that version in its Arch and `.apk`
  packages.
- The Arch repository root serves the release keyring as `agent-harbor-archive-keyring.asc`,
  like the APT and YUM roots. The Alpine root serves `keys/<keyname>.rsa.pub`, the file
  the package installs.
- infra mints the RSA key and seals its private half and its name. The release job
  refuses to sign with an RSA key whose public half is not in `packaging/keys/apk/`.
- Before upload, `build-and-upload-repos` installs from both repositories with signature
  checking on, as it does for APT and YUM.
- `scripts/verify-arch-repo.sh` and `scripts/verify-alpine-repo.sh` fail on a missing
  or invalid signature: of the database, of a package, or of `APKINDEX.tar.gz`.

### Linux Hot-Upgrade Requirements

The nfpm and Nix-bundler Linux packages may continue to place package-owned
files in conventional locations, but new daemon and runner processes must be
started through the stable launcher described in
[Upgrade-Compatible Runtime Layout](#upgrade-compatible-runtime-layout).

For native packages, `/usr/bin/ah` is a small launcher or wrapper. It resolves
the active payload in `/var/lib/agent-harbor/current` and then
execs `versions/<version>/bin/ah`. Package post-install hooks are responsible
for activating the newly installed payload into `/var/lib/agent-harbor/versions`
before invoking `ah server activate-installed-version`. The store is
root's; every other user's processes read it and record their live
references and pins under `/var/lib/agent-harbor/users/<uid>/`
([Store access by other users](#store-access-by-other-users)).

<!-- S3, approved by Zahary Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md
Part 12, AS3); not implemented until BPP-M2q. -->

The `ah-fs-snapshots-daemon` systemd units are a socket-activated pair: the
`.socket` unit owns the machine-wide `/run/agentharborfsd/ah-fs-snapshots-daemon`
rendezvous (restricted to the `agent-harbor` group, which the package creates
empty) and starts the `.service` on first connection. The service must not run in
a private mount namespace, or the clones it mounts are invisible to its callers
([FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md) § "Mount
Visibility"). The service avoids package-manager-owned binary paths for
long-running service execution. It can use a stable launcher in
`/usr/bin` as `ExecStart`, but that launcher resolves to the activated version
at service start. Package upgrades run `systemctl daemon-reload` only. They do
not stop or restart the service unless the package is being removed or the user
explicitly requests a privileged service upgrade.

On Alpine, whose init system is OpenRC, the `.apk` installs the OpenRC service
`/etc/init.d/ah-fs-snapshots-daemon` instead; the systemd units are not in the
`.apk`. OpenRC has no socket activation, so `supervise-daemon` runs the daemon,
through the same stable launcher, and the daemon binds the same
`/run/agentharborfsd/ah-fs-snapshots-daemon` rendezvous itself: before start the
service creates the directory with mode `0750`, owned by `root` and the
`agent-harbor` group, and refuses to start when the group does not exist, and
the daemon gives the socket mode `0660` and its directory's owner and group.
Operators allow datasets in `/etc/conf.d/ah-fs-snapshots-daemon`
(`AH_FS_SNAPSHOTS_DAEMON_OPTS`). Package upgrades do not stop or restart the
service; package removal stops it and removes it from every runlevel. Because
nothing would start a daemon on the next connection, `--idle-exit-after` is not
passed. The service passes `--replace-via /usr/bin/ah-fs-snapshots-daemon`
instead, and offers `rc-service ah-fs-snapshots-daemon upgrade`. The package's
upgrade hook runs that command after activating the new payload, when the
service is started. The daemon then replaces its own image with the activated
version at its first moment without live work, keeping its process and its
socket
([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md#under-openrc-idle-re-exec)).

<!-- IS-M6 S2, approved by Zahary Karadjov on 2026-11-23 (bpp-answers-2026-11-23.md
Part 2). -->

---

## macOS Packaging

### Design Constraints

Apple's platform imposes constraints that fundamentally shape the macOS packaging approach:

1. **FSKit extensions require an app bundle** — The `AgentHarborFSKitExtension.appex` must live
   in `Contents/Extensions/` of a host application. There is no way to distribute a FSKit
   extension as a standalone binary.
   ([Apple docs: Installing System Extensions and Drivers](https://developer.apple.com/documentation/systemextensions/installing-system-extensions-and-drivers))

2. **App must be in `/Applications`** — FSKit extension enablement only works when the
   host app is installed in `/Applications` (or a subdirectory of it). Running from
   `~/Downloads` or a build directory will fail to register the extension.

3. **Code signing with Developer ID** — Required for distribution outside the App Store.
   Unsigned or ad-hoc-signed apps are blocked by Gatekeeper on other users' machines.

4. **Notarization** — Apple scans the binary for malware and issues a ticket that
   Gatekeeper verifies. Without notarization, users see a scary "unidentified developer"
   dialog that most won't bypass.

5. **SIP (System Integrity Protection)** — Blocks `DYLD_INSERT_LIBRARIES` on system
   binaries in `/usr/bin/`. This drives the need for sandbox-tools (see below).

6. **Single self-contained bundle** — Unlike Linux where components are split into
   separate packages, macOS users expect a single `.app` that contains everything.

### macOS App Bundle Structure

The end-user macOS app bundle is an Electron application. The Electron app serves as the
host bundle that contains the FSKit system extension and the `ah` CLI binary as additional
resources. A separate native SwiftUI application (`AgentHarbor.app`) exists in the
repository as a development playground but is **not** shipped to end users.

Code that needs a Node.js runtime from the installed app (for example `ah ask`,
and the ah-lib loop driver behind `ah review` and `ah exec`) uses the app's
`ah-node` ([PKG-REQ11](#pkg-req11-the-app-runs-its-nodejs-programs-on-ah-node-and-never-runs-electron-as-nodejs-statusapproved));
until AHE-M3 it uses `node` on `PATH` (PKG-REQ11 as amended 2026-12-16), and the
automatic Node.js choice does not offer the installed app's Electron.
It finds the app by electron-builder's `productName`, never under the SwiftUI
app's name. It never runs the app's Electron executable as Node.js: the shipped
app's `RunAsNode` fuse is off, so Electron ignores `ELECTRON_RUN_AS_NODE` and would
open the GUI instead.

The ah-lib loop driver compiles to CommonJS and `require()`s the ESM-only
`@agent-harbor/sdk`, `@agent-harbor/workflow-sdk` and
`@agent-harbor/milestones-file`, which needs a runtime with `require(esm)`
(Node.js 20.19, 22.12, 23 or newer). The automatic interpreter choice
(`NodejsInterpreter::Auto`, `crates/ah-core/src/nodejs_interpreter.rs`)
therefore runs each runtime it finds, the app's `ah-node` first and then `node`
on `PATH`, with a probe that reads Node.js's `process.features.require_module`,
and takes the first that reports it. `ah-node` runs the Node.js of the Electron
release the app pins (Node.js 24 for Electron 44), so a Mac with only the app
installed runs the workflows on it
([PKG-REQ5](#pkg-req5-the-shipped-macos-app-runs-on-electron-35-or-newer-so-it-can-run-the-workflows-itself-statusapproved)).
An app without `ah-node` is skipped, and `node` on `PATH` is used. The lookup
takes the first install location that holds the app, so an old app in
`/Applications` is skipped even when a newer one is in `~/Applications`. On
Linux and Windows the app has no `ah-node` until AHE-M4 and its Electron's `RunAsNode`
fuse is off too, so the choice there is `node` on `PATH` (the Linux packages' `nodejs`
dependency); once `ah-node` ships there, it is found first as on macOS.
Before the probe existed, finding the app (since the lookup used its real
name) made every `ah review` and `ah exec` workflow on a Mac with the app
installed fail with `ERR_REQUIRE_ESM` before any agent started.

```
Agent Harbor.app/                    # Electron app bundle (one per architecture)
  Contents/
    MacOS/
      Agent Harbor                   # Electron main process
    Extensions/
      AgentHarborFSKitExtension.appex/     # FSKit filesystem extension (macOS 15.4+)
    Library/
      LoginItems/
        Agent Harbor Background Process.app/   # Tier-1 Background Process (see below)
          Contents/
            MacOS/ah-background      # Tray, global shortcuts, launcher, hold-to-talk
            Info.plist               # com.agentharbor.AgentHarbor.BackgroundProcess
    Resources/
      cli/
        ah                           # CLI binary (with embedded webui)
        ah-fs-snapshots-daemon       # Privileged sandbox daemon (required)
        llm-api-proxy                # LLM API proxy (routing, metrics, translation)
        oq                           # Org query/schema CLI (named in AH_OQ_BIN by ah)
        ah-mcp-connector             # Built-in SaaS connector server (started only from beside ah)
        codex                        # AI coding agent (upstream's executable, not the Nix wrapper; see below)
        codex-code-mode-host         # Code Mode host codex spawns from beside itself
        codex-acp                    # AI coding agent (ACP variant)
        claude-code-acp              # /bin/sh launcher: ah-node runs the adapter; node on PATH until AHE-M3 (see below)
        claude-code-acp-runtime/
          package/                   # The claude-agent-acp npm tree (dist/, node_modules/)
          claude                     # The pinned Claude Code (claude-code-default) the adapter runs
        activate-system-extension    # FSKit extension activator utility
      sandbox-tools/                 # Non-SIP GNU tools (see Sandbox Tools Rationale)
        bin/
          bash, grep, sed, ...       # GNU alternatives not protected by SIP
        lib/
          libgmp.10.dylib, ...       # Bundled dylibs (portable, no /nix/store refs)
      daemons/
        com.agentharbor.daemon.plist # LaunchDaemon plist for ah-fs-snapshots-daemon
    Info.plist
    embedded.provisionprofile        # Production only (Developer ID builds)
```

**Bundled AI agents:** `build-ai-agents-darwin` stages the agents from
`.#ai-coding-agents` through `scripts/stage-macos-ai-agents.sh`. In that Nix
output `bin/codex` is a `makeBinaryWrapper` executable that execs an absolute
`/nix/store` path, so the bundle ships the executable it wraps
(`bin/.codex-wrapped`, upstream's prebuilt release binary) as `cli/codex`,
with `cli/codex-code-mode-host` beside it: since 0.143.0 codex spawns Code
Mode's host from the directory of its own executable. The wrapper's `PATH`
prefix (the store's `ripgrep`) is not recreated; codex finds `rg` on the
user's `PATH`, as upstream's standalone binary does. The staging script
refuses a `codex` or `codex-code-mode-host` that contains any `/nix/store`
string, and a `codex-acp` that is a Nix wrapper; `codex-acp`'s remaining store
references are dylib load commands, which `scripts/fix-macos-nix-refs.sh`
rewrites or refuses.

`claude-code-acp` (the `claude-agent-acp` adapter) is a Node.js program, and
in the Nix output it is two shell wrappers around the store's Node.js, the
store's JS tree and the store's `claude`. The bundle runs it on the app's
`ah-node` ([PKG-REQ11](#pkg-req11-the-app-runs-its-nodejs-programs-on-ah-node-and-never-runs-electron-as-nodejs-statusapproved)). This is K1 (b) as the operator decided it on
2026-12-06: it replaces K1 (a) of 2026-11-23, which ran the adapter on the app's own
executable as Node.js and cannot work while the app's `RunAsNode` fuse is off. The
staging script writes:

- `cli/claude-code-acp`, a `/bin/sh` launcher. It derives every path from its
  own location (following symlinks) and execs `ah-node` on the adapter's entry
  point in `claude-code-acp-runtime/package/`. Until AHE-M3 (PKG-REQ11 as amended
  2026-12-16) it execs the `node` on `PATH` instead, and with none it exits 127
  with a message that names the fix (install Node.js 22.12 or newer on `PATH`).
  It sets `CLAUDE_CODE_EXECUTABLE` to the bundled `claude`, overriding the
  caller's as the Nix wrapper's `--set` does, and `DISABLE_AUTOUPDATER=1` and
  `DISABLE_INSTALLATION_CHECKS=1`, as the Nix package of the pinned Claude
  Code does. Outside an app bundle it exits 127 and says so. There is no
  bootstrap script: nothing the adapter starts inherits an
  `ELECTRON_RUN_AS_NODE`.
- `cli/claude-code-acp-runtime/package/`, the adapter's npm package copied
  from the Nix output, without `node_modules/.bin` and without the Claude
  Agent SDK's per-platform native Claude Code (an optional dependency, about
  200 MB, which the adapter uses only when `CLAUDE_CODE_EXECUTABLE` is
  unset). Store shebangs (`patchShebangs`) are restored to
  `#!/usr/bin/env <interpreter>`; any other `/nix/store/<hash>-` path in the
  tree or the launcher fails the staging.
- `cli/claude-code-acp-runtime/claude`, the executable the Nix wrapper's
  `CLAUDE_CODE_EXECUTABLE` names (its `.claude-wrapped`, upstream's release
  binary). The bundle therefore runs the same pinned `claude-code-default` as
  every other packaged adapter (the `claude-agent-acp-pinned-claude-code`
  check). It is signed with its own entitlements
  ([Entitlements](#entitlements)).

`ah-node` runs under the hardened runtime with its own entitlements
([Entitlements](#entitlements)), and the adapter loads no native module. The
adapter's `_meta.terminal-auth` login methods name `process.execPath`, which is
`ah-node`. Agent Harbor does not run those methods (it selects a credential
headlessly), so this matters only to another ACP client pointed at the bundled
launcher.

<!-- K1-A1 (this "Bundled AI agents" text for claude-code-acp and the
claude-code-acp-runtime/ entries of the layout tree above: the pinned
claude-code-default instead of the SDK's own Claude Code, the launcher's
variables, the ELECTRON_RUN_AS_NODE bootstrap and the terminal-auth limit):
Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2).
K1 (b), approved 2026-12-07 by ZK, replaces its ELECTRON_RUN_AS_NODE launcher and
bootstrap with ah-node. -->

**Why K1 (a) was replaced (2026-11-24 to 2026-12-06):** the DMG's app
cannot run the launcher. electron-builder's `afterPack` flips the hardened
Electron fuses on every platform (`electron-app/build-resources/fuses.config.cjs`),
and they disable `RunAsNode`, as
[Sensitive-Store-Key-Custody.md § Tier 1, "Client hardening"](Sensitive-Store-Key-Custody.md)
requires. With that fuse disabled Electron ignores `ELECTRON_RUN_AS_NODE`, so the
launcher starts the GUI app instead of Node.js. Release dry runs 45320467851 and
45414257822 show this: the process was killed (SIGKILL) after 5 s with no output.
K1 (a) and the Client hardening requirement cannot both hold. The
Sensitive-Data-Sources owner kept the fuse off (2026-11-25), and the operator chose
Agent Harbor's own Electron with `ah-node` and no interim runtime (2026-12-06), so
macOS releases waited for AHE-M3, until the operator's amendment of 2026-12-16 let them
run the adapter on `node` on `PATH` meanwhile (PKG-REQ11). See
`issues/2026-11-24-the-signed-macos-apps-bundled-claude-code-acp-is-killed-with-sigkill-when-the-release-check-starts-it.org`.

`scripts/check-macos-claude-code-acp.sh` checks a signed app under `env -i`.
First it checks what PKG-REQ11 requires of the app: its Electron fuse wire has
`RunAsNode` off (the check fails if it is on), and, from AHE-M3, `ah-node` is signed
with the identifier `com.agentharbor.AgentHarbor.ah-node` and exactly the
entitlements of its file. Until AHE-M3 it runs the launcher with the directory of the
caller's `node` as the only addition to `PATH`, and once with no `node` on `PATH`,
where the launcher must exit 127 naming the fix.
Then
`claude-code-acp --version` prints the bundled adapter's version,
`claude-code-acp --cli --help` reaches Claude Code through the adapter, and the
bundled `claude --version` reports `claude-code-default`. Each command is
bounded at 300 s, at least twice the slowest first launch of a freshly signed
executable measured on the release runners (46 s). Each report gives the
elapsed time, the signal that ended the command, if any, and the processes it
started. The release job runs it after "Sign App Bundle", and the fleet signing job in its verification.
`tests/macos_claude_code_acp_contract.py` (`just
test-macos-claude-code-acp-contract`, in CI) holds the staging, the launcher,
the signing arguments and the check to this text; `just
test-macos-claude-code-acp-staging` also stages the host's real adapter and
runs it through the launcher.

**Background Process bundle:** The GUI starts the Tier-1 Background Process from
`Contents/Library/LoginItems/Agent Harbor Background Process.app`
([Auto-Daemonization.md](Auto-Daemonization.md), "Tier 1"). electron-builder copies
the staged `ah-background` to `Contents/Resources/cli/` (`extraResources`), and the
`afterPack` hook moves it into that bundle with
`crates/ah-background/macos/make-app-bundle.sh`. The bundle is signed with its own
entitlements (see [Entitlements](#entitlements)). A release build that lacks the
bundle, or whose bundle lacks its entitlements, fails the release workflow (see
[CI (Production)](#ci-production)).

**Apple Silicon only:** macOS releases are built for Apple Silicon (arm64) only
([PKG-REQ4](#pkg-req4-macos-releases-are-apple-silicon-only-and-every-channel-says-so-statusproposed)).
The `ort` crate has had no `x86_64-apple-darwin` ONNX Runtime prebuilt since v0.4.0, so
there is no Intel build, DMG or tarball. The DMG contains a single-architecture app
bundle with binaries named using their original names (e.g. `ah`, not `ah-arm64`), and
there is no universal/fat DMG. Release artifacts carry the `arm64` suffix
(`AgentHarbor-<version>-arm64.dmg`, `ah-macos-arm64.tar.gz`). Intel Macs are not
supported, and no channel may suggest otherwise.

**Why Electron as the host bundle:** The FSKit extension must live inside a `.app` bundle
in `/Applications`. Rather than shipping two separate apps (a SwiftUI host just for FSKit +
an Electron GUI), the Electron app serves both roles: it provides the desktop GUI _and_
acts as the host for the system extension. This gives users a single app to install.

**Hot-upgrade role:** Files under `Contents/Resources/` are the package source
for activation. Long-running user daemons and `ah agent record` runners execute
from `~/Library/Application Support/Agent Harbor/versions/<version>/`, not
directly from the app bundle. The privileged snapshot daemon executes from
`/Library/Application Support/Agent Harbor/privileged/versions/<version>/`
after its `install` subcommand stages that payload with root-owned permissions.

The app bundle includes `sandbox-tools` under `Contents/Resources/sandbox-tools/`
so activated payloads can copy the non-SIP GNU binaries together with the CLI
payload. See [Sandbox Tools Rationale](#sandbox-tools-rationale) for details.

### Sandbox Tools Rationale

Agent Harbor's command tracing uses `DYLD_INSERT_LIBRARIES` interpose shims to intercept
filesystem operations made by AI coding agents. On macOS, SIP (System Integrity Protection)
blocks library injection into any binary under `/usr/bin/`, `/usr/sbin/`, or `/bin/`.

**The problem:** When an AI agent runs `/usr/bin/bash` or `/usr/bin/grep`, the interpose
shim is silently stripped by the kernel. Command tracing sees nothing.

**The solution:** Ship GNU alternatives from Nix that are _not_ SIP-protected. The `ah`
binary is wrapped with `AH_SANDBOX_TOOLS_DIR` pointing to a directory containing:

- `bashInteractive`, `coreutils`, `findutils`, `gnugrep`, `gawk`, `gnused`
- `gnutar`, `gzip`, `xz`, `which`, `gitMinimal`

When sandbox-tools are available, `ah` uses these instead of the system binaries, allowing
interpose shims to work.

**When sandbox-tools are needed:**

- Pre-macOS 15.4, when using the FUSE transport with interpose-based tracing
- On macOS 15.4+ with FSKit, the filesystem extension intercepts operations at the VFS
  layer, eliminating the need for interpose shims in many (but not all) scenarios

**Packaged layout:**

- The Nix flake provides `sandbox-tools` as a `symlinkJoin` of the GNU packages
  above, and `ah-binary` is wrapped with `AH_SANDBOX_TOOLS_DIR` pointing to it.
- The DMG copies `nix-out/sandbox-tools/bin` and
  `nix-out/sandbox-tools/lib` into `Contents/Resources/sandbox-tools/`; the
  activation step preserves that relative layout for runners.

### What Goes in the DMG vs. What's Separate

| Distribution Channel             | Contents                                                                                           | Target User         |
| -------------------------------- | -------------------------------------------------------------------------------------------------- | ------------------- |
| **DMG** (primary)                | `Agent Harbor.app` (Electron) containing GUI + CLI + daemon + Background Process + FSKit extension | Typical macOS users |
| **Homebrew cask** `agent-harbor` | The same `Agent Harbor.app` as the DMG; links `ah` into `$(brew --prefix)/bin`                     | Homebrew users      |

The Homebrew formula `agent-harbor`, which installed the CLI alone, is retired
(operator decision 2026-11-21, Zahary Karadjov; PKG-REQ10). It had no users, so
it is retired at once, with no deprecation window: the release no longer stages it,
and it is deleted from the tap. With only the cask left,
`brew install agent-harbor/tap/agent-harbor` installs the cask.

### DMG Distribution

The DMG uses a drag-to-Applications layout (not `.pkg` installer). Rationale:

- FSKit extensions are managed at runtime by the app — no installer actions needed
- The extension is an ExtensionKit app extension in `Contents/Extensions/`. It
  is enabled per user (`ah system enable-extensions`, below), not installed
  through the SystemExtensions framework
- This is the same approach used by
  [Tailscale's standalone macOS variant](https://tailscale.com/kb/1065/macos-variants)

**Two DMG pipelines exist:**

1. **electron-builder DMG** (primary, for end users): Configured in `electron-builder.yml`
   under the `dmg:` section. Produces the Electron-based `Agent Harbor.app` with all bundled
   resources. Built via `just build-electron-macos-dmg`. The DMG window positions the app
   icon and an `/Applications` symlink for drag-and-drop installation.

2. **`scripts/build-dmg.sh`** (for the SwiftUI dev bundle): Uses `hdiutil` directly. This
   is only used for the SwiftUI development app, not for end-user distribution.

### Nix-Built macOS App

> **Status:** Implemented for `aarch64-darwin` as the flake output
> `agent-harbor-macos-app` ([`nix/macos-app.nix`](../nix/macos-app.nix)).
> Not yet built on a Mac in CI; see [Verification](#verification-of-the-nix-built-app).
> ☐ The fleet's copy is not yet Developer ID signed and notarized in CI
> ([PKG-REQ7](#pkg-req7-the-fleets-pinned-macos-app-is-developer-id-signed-and-notarized-in-ci-then-moves-to-electron-44-statusapproved),
> [PKG-REQ9](#pkg-req9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved),
> "Signing" below); fleet Macs install the ad-hoc-signed store output.

**Problem.** A fleet host that pins this repository's flake by revision gets
`ah` from that revision, but `Agent Harbor.app` exists only as an
electron-builder DMG built from a checkout. Moving the pin therefore updated
the CLI and never the app. The flake must produce the app from the same pinned
sources:

```bash
nix build github:agent-harbor/agent-harbor/<rev>#agent-harbor-macos-app
# -> result/Applications/Agent Harbor.app
```

**Decision: a pure Nix derivation, not a fetched DMG.** The fallback this
section was required to consider — CI publishing a signed DMG per `agents`
commit with a stable URL, and a flake output that fetches it by hash — was
rejected because every input of the app can be built or pinned inside the Nix
sandbox:

| Bundle part                             | How the derivation produces it                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Electron runtime                        | The upstream `electron-v<version>-darwin-arm64.zip` for the **exact** `electron` version in `electron-app/package.json`, fetched by `fetchurl` with the SHA-256 that Electron publishes in the release's `SHASUMS256.txt`. Evaluation fails if `package.json` names a version with no recorded hash.                                                                                                                                                                                                                                                                                                                                                   |
| Main, preload and renderer bundles      | `yarn build:dev` in `electron-app/`, the same command `scripts/build-macos-electron-app.sh` runs, offline from the fixed-output yarn cache that already backs the WebUI build ([`nix/webui-csr.nix`](../nix/webui-csr.nix)). The cache is pinned for all four flake systems, so no new fixed-output hash exists. `scripts/check-electron-app-payload.py` then checks the output against `electron-app/bundle-files.json` (every preload and renderer the main process loads), here and again on the finished bundle before signing; the DMG script runs the same check before electron-builder ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) DAPP-REQ1). |
| `Contents/Resources/app/node_modules`   | `yarn workspaces focus --production agent-harbor-gui`: the production dependency closure (Playwright and what it needs), the pruning electron-builder performs.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `Contents/Resources/cli/`               | The flake's own `ah` derivation (the unwrapped binary, built together with `ah-command-relay`, `ah-mcp-connector`, `llm-api-proxy` and `ah-fs-snapshots-daemon`) plus the command-trace shim and the flake's `oq` (the `org-query` revision `Cargo.lock` pins). [`scripts/bundle-macos-dylib-closure.sh`](../scripts/bundle-macos-dylib-closure.sh) copies every non-system dylib they load into `cli/lib/` and rewrites the references, so the payload has no `/nix/store` reference.                                                                                                                                                                 |
| `Contents/Library/LoginItems/`          | `Agent Harbor Background Process.app`, as `crates/ah-background/macos/` describes it. `ah-background` is the workspace build of that package; the Skia archive its build script would download is a fixed-output `fetchurl` passed as `SKIA_BINARIES_URL`. It links only system libraries and frameworks, so `bundle-macos-dylib-closure.sh` finds nothing to copy and `Contents/MacOS/` holds the binary alone (a non-system dylib would go to `Contents/MacOS/lib/`). The bundle is signed with its own `entitlements.plist` (audio input).                                                                                                          |
| `sandbox-tools/`, `ah-lib/`, `daemons/` | The existing `sandbox-tools-portable` derivation, `ah-lib/`, and the LaunchDaemon plist, at the paths `electron-builder.yml` uses.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Branding and Info.plist                 | [`scripts/assemble-macos-app.py`](../scripts/assemble-macos-app.py) does electron-builder's rebranding: renames the executable and the four helper apps, and writes the bundle id, name, version, icon, category, copyright, `agent-harbor://` URL scheme and `extendInfo` keys. It also records the source revision as `AgentHarborSourceRevision`.                                                                                                                                                                                                                                                                                                   |
| Same-build CLI record                   | `Contents/Resources/cli/same-build-cli`: the exact executable path and cdhash of the standalone `ah` package of the same revision, written by `assemble-macos-app.py --same-build-cli` ([below](#same-build-cli)).                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Signature                               | `rcodesign sign` (ad hoc) over the finished bundle, inside out. The fleet's copy is re-signed with the Developer ID after the build, in CI (see "Signing" below).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |

The alternatives were rejected for these reasons:

- **nixpkgs' `electron`.** The app pins Electron 41.10.7
  ([PKG-REQ5](#pkg-req5-the-shipped-macos-app-runs-on-electron-35-or-newer-so-it-can-run-the-workflows-itself-statusapproved)),
  while the pinned nixpkgs' `electron_41` is 41.3.0. Building the app against
  a different Electron release than the DMG means the Nix-installed app and
  the released app would behave differently, so both builds move together,
  from the one `electron` version in `electron-app/package.json`. Fetching the
  upstream archive is exactly what nixpkgs' own `electron-bin` does on Darwin,
  at the version the app requires; the Agent Harbor nixpkgs fork carries
  41.10.7 with the same hash. The next pin is the fork's current Electron 44
  release (44.11.3 on 2026-11-22; the decision of 2026-11-21 named 44.10.2,
  amended 2026-11-22), after the fleet's app is signed
  ([PKG-REQ7](#pkg-req7-the-fleets-pinned-macos-app-is-developer-id-signed-and-notarized-in-ci-then-moves-to-electron-44-statusapproved),
  [PKG-REQ9](#pkg-req9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved)).
- **electron-builder inside the sandbox.** It downloads Electron and its
  helper binaries at build time, and it signs through Apple's `codesign` and
  Keychain. Neither works in a sandboxed build.
- **A fetched, CI-built DMG.** It needs a release pipeline that runs per
  commit, a stable artifact host, and a hash committed after the artifact
  exists, which is a revision behind the flake that references it. It remains
  the right tool for _notarized_ distribution (below), not for pinning.

**ONNX Runtime and `@rpath`.** `ah` links ONNX Runtime dynamically through the
`ort` crate (`ORT_PREFER_DYNAMIC_LINK=1`, `ORT_LIB_LOCATION` set to the Nix
`onnxruntime` lib dir). On macOS the dependency is recorded as
`@rpath/libonnxruntime.<ver>.dylib`, the library's install name, and the crate
emits no `LC_RPATH`. A darwin `ah` linked that way loads only when the dynamic
loader is pointed at the library through `DYLD_*` variables, which SIP strips
from processes started through protected binaries. It also stopped the app
build: the dylib-closure step resolves `@rpath` the way dyld does, through the
binary's own `LC_RPATH` entries, and found none.

The fix is made where the binary is linked. On darwin, `ah-binary` and
`ah-binary-unwrapped` (and therefore the app's CLI payload) are built with
`CARGO_TARGET_<TRIPLE>_RUSTFLAGS` set to
`-C link-arg=-Wl,-rpath,<onnxruntime>/lib` (`onnxruntimeDarwinRpathEnv` in
[`nix/packages.nix`](../nix/packages.nix)). Cargo appends that variable to the
`[target.<triple>].rustflags` nixpkgs' cargo setup hook writes, where
`RUSTFLAGS` would replace them. The darwin `ah` package therefore loads with
no environment variable, as the dev shell's binaries already did
([`nix/devshell.nix`](../nix/devshell.nix) bakes the same rpath into them).
The attribute is empty on Linux, where the ELF dependency is a plain soname
found through `RUNPATH`, so the Linux derivations are unchanged. The other
packages that link ONNX Runtime are Linux-only.

In the bundle, `bundle-macos-dylib-closure.sh` resolves each `@rpath/<name>`
through the binary's `LC_RPATH` entries (`@loader_path` and `@executable_path`
expanded), copies the library into `cli/lib/`, and rewrites the reference to
`@loader_path/lib/<name>`. It deletes every `/nix/store` rpath and gives each
file that loaded through `@rpath` the bundle's own rpath (`@loader_path/lib`
from `cli/`, `@loader_path` inside `cli/lib/`). An `@rpath` dependency that no
`LC_RPATH` entry resolves is a hard error that lists the entries searched. The
script does not look for the library elsewhere, because such a binary would
not load outside the bundle either.

`electron-builder.yml` stays the source of truth for the bundle identity. Nix
cannot parse YAML, so `nix/macos-app.nix` restates each value it uses and
evaluation fails when the YAML no longer contains that value verbatim.

**What the Nix-built app does not contain**, compared with the DMG:

- **The FSKit extension.** `AgentHarborFSKitExtension.appex` is a Swift 6
  package (`swift-tools-version: 6.0`, C++ interoperability) that links the
  FSKit framework of the macOS 15.4+ SDK. The pinned nixpkgs provides Swift
  5.10.1, which cannot compile against that SDK's Swift interfaces; this is
  why `adapters/macos/xcode/AgentHarborFSKitExtension/build.sh` deliberately
  pins the system Xcode toolchain, which the Nix sandbox does not have. The
  extension is also useless without signing: its
  `com.apple.developer.fskit.fsmodule` entitlement is restricted and needs a
  Developer ID signature and a provisioning profile, which are secrets. The derivation therefore accepts a separately built and signed
  extension, `agent-harbor-macos-app.override { fskitExtension = <path to
AgentHarborFSKitExtension.appex>; }`, places it at `Contents/Extensions/`,
  and keeps its signature out of the ad-hoc pass. Activating it still requires
  the host re-signed as described below. Without the extension, snapshot
  provider selection falls back to the next provider
  ([CLI-FS-Snapshot-Provider-Selection.md](CLI-FS-Snapshot-Provider-Selection.md)).
- **The bundled AI agents** (`codex`, `codex-acp`, `claude-code-acp`). A
  Nix-managed host installs them from the same flake (`ah-agents`), and the
  Nix builds of these agents reference the store, so copying them into a
  relocatable bundle would not make them portable.
- **The provisioning profiles** and anything else that depends on signing
  secrets.

**Signing.** The output is ad-hoc signed by
[`rcodesign`](https://gregoryszorc.com/docs/apple-codesign/main/), which runs
in the sandbox without a Keychain. Every nested framework, helper app and loose
Mach-O file (`cli/`, `sandbox-tools/`) is signed before the main executable and
the resource seal. The main app and the helpers carry only the unrestricted
entitlements of `entitlements.mac.inherit.plist` (JIT and unsigned executable
memory). The app-group entitlement of `entitlements.mac.plist` is omitted: it
belongs to a Developer ID signature. (`entitlements.mac.plist` claims no
restricted entitlement; AMFI refuses to launch a binary claiming one that no
profile authorizes.) The hardened runtime is not enabled. An ad-hoc signature
is enough on Apple Silicon for a bundle that arrives without the quarantine
attribute, which is the case for a bundle copied out of the Nix store.
Gatekeeper rejects it if it is downloaded through a browser.

Developer ID signing and notarization cannot happen in the sandbox, because
they need the signing key, provisioning profiles and network access to Apple's
notary service. They are a post-build step over the Nix output, in the same
order as [Signing Order](#signing-order):

1. Copy the bundle out of the store (`ditto`) and make it writable.
2. Sign the FSKit extension (if supplied) with its own entitlements and
   embedded provisioning profile.
3. Embed the host provisioning profile at `Contents/embedded.provisionprofile`
   and sign the bundle with the Developer ID identity,
   `rcodesign sign --for-notarization` (hardened runtime and secure timestamp)
   and the full `entitlements.mac.plist`, with `entitlements.mac.inherit.plist`
   scoped to the four helper apps.
4. Submit and staple, as the release workflow does:
   `xcrun notarytool submit --wait` with the App Store Connect key, a check
   that the submission's status is `Accepted`, and `xcrun stapler staple`.
   <!-- M4-A3 (notarytool with the Accepted check and stapler, as the
   release does, instead of rcodesign notary-submit): Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2). -->

These are the steps the release workflow performs on the electron-builder
output. Running them on the Nix output gives a notarized app that is
byte-for-byte traceable to a flake revision.

**The fleet's copy is signed in CI**
([PKG-REQ7](#pkg-req7-the-fleets-pinned-macos-app-is-developer-id-signed-and-notarized-in-ci-then-moves-to-electron-44-statusapproved),
operator decision of 2026-11-21). The CI that builds the fleet pin runs the
four steps above on `agent-harbor-macos-app-release` of the pinned revision,
with the credentials of the release workflow's `build-macos` job, which exist
only as CI secrets and are never placed on a host. Step 3 also writes the
same-build CLI record ([below](#same-build-cli)) before it seals the bundle's
resources. The signed, stapled bundle is published with its hash, and fleet
Macs install that bundle, not the ad-hoc store output (see Installation). The
ad-hoc store output stays what `nix build` gives a developer. ☐ Implemented,
not yet run: the workflow below exists, and no run has signed a fleet app
yet. The job, where it publishes
the signed bundle and what the pin records were specified on 2026-11-22
([PKG-REQ9](#pkg-req9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved)): a workflow in this repository, dispatched or started by a
`fleet-sign/<sha>` tag, `.github/workflows/fleet-pin-sign-macos.yml`, signs the app and the
standalone `ah` of a revision and publishes them as zips under
`macos/<revision>/` in the fleet store's `agent-harbor-fleet` bucket, and
the pin records the revision and the
zips' SHA-256 hashes.

The standalone `ah` package (`packages.aarch64-darwin.ah`) has its own
post-build step, `just sign-macos-cli <output>`: on the Mac, with the
developer's `CODESIGN_IDENTITY`, it installs a signed copy outside the store,
so that the macOS Keychain keeps the device CA key in the team's partition
across upgrades
([Remote-LLM-Proxy-Trust.md § Signing the fleet's `ah`](Remote-LLM-Proxy-Trust.md#signing-the-fleets-ah-follow-up-of-operator-decision-1)).
For fleet Macs the operator's decision of 2026-11-22 replaces it: the CI step
that signs the fleet's app also signs and notarizes the release channel's
standalone `ah` with the Developer ID, and fleet Macs install that copy at
`/Library/Application Support/Agent Harbor/fleet-cli/<revision>/`
([PKG-REQ9](#pkg-req9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved), ☐ not implemented). `just sign-macos-cli`
stays the way to sign it on a developer Mac.

**Installation.** The app is installed by copying it to `/Applications`. A
symlink is not enough, because system extension activation and Launch
Services expect a real bundle there ([Design Constraints](#design-constraints)):

```bash
nix build github:agent-harbor/agent-harbor/<rev>#agent-harbor-macos-app --out-link /tmp/agent-harbor-app
sudo rm -rf "/Applications/Agent Harbor.app"
sudo ditto "/tmp/agent-harbor-app/Applications/Agent Harbor.app" "/Applications/Agent Harbor.app"
```

Fleet Macs install the CI-signed bundle of the pinned revision the same way,
by `ditto` into `/Applications`, after checking the hash the pin records for
its zip and unpacking it ([PKG-REQ9](#pkg-req9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved), items 7 and 8); the
commands above and the snippet below show the ad-hoc store output, which is
what a host without the signed bundle installs ☐ (the fleet's installers
still copy the store output until PKG-REQ7 is implemented).

No code in the copied payload loads anything from `/nix/store`, so
garbage-collecting the app's store path afterwards is safe. The one store
path the bundle names is data: the same-build CLI record (below), which keeps
the standalone `ah` of that revision in the app's closure and simply matches
nothing if that `ah` is not installed. On nix-darwin, the same copy runs from the
activation script whenever the pinned revision changes. `Info.plist` carries
`AgentHarborSourceRevision`, so it differs between revisions:

```nix
system.activationScripts.postActivation.text = ''
  app="${inputs.agent-harbor.packages.aarch64-darwin.agent-harbor-macos-app}/Applications/Agent Harbor.app"
  dest="/Applications/Agent Harbor.app"
  if ! cmp -s "$app/Contents/Info.plist" "$dest/Contents/Info.plist"; then
    if pgrep -f "$dest/Contents/" >/dev/null; then
      echo "warning: processes are running from $dest; not replacing it." >&2
      echo "warning: stop them and run the activation again." >&2
    else
      rm -rf "$dest"
      ditto "$app" "$dest"
    fi
  fi
'';
```

The `pgrep` guard defers the copy while any process runs from the bundle:
the app, its helpers, the bundled daemon and session runners started by
`Contents/Resources/cli/ah`, and the sandbox LaunchDaemon if the app installed
it. The bundle stays at the old revision, the `Info.plist` comparison still
differs, and the next activation copies the bundle once those processes have
stopped. The sandbox LaunchDaemon never stops by itself (its plist sets
`RunAtLoad` and `KeepAlive`), so on a Mac that has it the operator boots it out
before that activation and bootstraps it again after the copy.

In the [hot-upgrade model](Daemon-Hot-Upgrades.md#macos) the bundle is a
package source only, and daemons and runners execute from the activated
payload under `~/Library/Application Support/Agent Harbor/`. That macOS
activation step is not implemented yet: the app starts `ah` directly from
`Contents/Resources/cli/` (`electron-app/src/main/ah-webui-subprocess.ts`), so
an `ah` process started from the bundle may still need files at its path.
Quitting the app does not stop these processes. The app runs `ah webui`, which
starts the per-user daemon (the hidden `ah daemon serve --daemon-child`, which owns
`acp.sock`) as a detached process and then exits. By design
([Auto-Daemonization.md](Auto-Daemonization.md)), that daemon is shared with
every `ah` client and exits by itself only after its idle timeout
(`daemon.idle-timeout-secs`, 24 h by default), and not at all while it holds an
active fleet enrollment ("start tasks from anywhere" on and signed in). The app's quit
handler (`stopAhWebui`) signals only the `ah webui` child it spawned, and that
child has already exited, so quitting stops nothing. Until activation lands, a
replacement must stop and wait for every process that runs from the bundle,
in this order: stop or finish its sessions, quit the app, send SIGTERM to the
daemon (`kill` the `pid=` that `ah server status` prints; the daemon
has no stop subcommand), unload the sandbox LaunchDaemon if it is installed
(`launchctl bootout system/com.agentharbor.daemon`), and wait until
`pgrep -f "/Applications/Agent Harbor.app/Contents/"` finds nothing. The steps
are in [Installing and Upgrading](../docs/Installing-And-Upgrading.md#macos-app-from-the-nix-flake).
The `rm -rf` above (and in the snippet) is the interim manual path,
not the staged, deferred-cleanup install that
[Daemon-Hot-Upgrades.md § macOS](Daemon-Hot-Upgrades.md#macos) requires of a
production installer. The CLI that nix-darwin's `services.agent-harbor`
installs is unaffected, because it comes from the `ah` flake package, not from
the app.

#### Same-build CLI

**Problem.** On a host with both the flake app and the flake's standalone
`ah` (`packages.aarch64-darwin.ah`) of one revision, the daemon is usually the
app's `Contents/Resources/cli/ah`. Both are ad-hoc signed, so the daemon has
no team to compare and accepted only its own executable: every
daemon-backed command of the standalone CLI failed with "this unsigned build
accepts only its own executable, not `<store>/bin/.ah-wrapped`".

**Decision: the app records the identity of the CLI built with it.** The app
derivation takes the standalone `ah` derivation as an input and passes its
real executable, `${ah}/bin/.ah-wrapped` (the file the `bin/ah` wrapper
`exec`s), to `assemble-macos-app.py --same-build-cli`. The script computes
that file's cdhash at build time (the hash of the code directory with the
strongest hash type, truncated to 20 bytes, which is what macOS reports as
`kSecCodeInfoUnique`) and writes, mode `0444`:

```text
format=1
executable=/nix/store/<hash>-agent-harbor-cli-<version>/bin/.ah-wrapped
cdhash=<40 hex digits>
```

The bundled daemon admits a peer whose resolved executable path is exactly
that path and whose running code has exactly that cdhash. The rule, the
record's safety checks and the threat model are in
[Sensitive-Data-Sources.md § Daemon authentication as implemented
(SDS5)](Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5).

The alternatives were rejected for these reasons:

- **Trusting the Nix store as a location** (any peer under `/nix/store`, or
  any `agent-harbor-cli` store path). Every local user can build arbitrary
  derivations into the store, so the location proves nothing about the code.
- **Path only, without the cdhash.** An input-addressed store path is fixed
  before its contents exist; the cdhash ties the trust to the bytes that were
  built, and is what the kernel validates the running pages against.
- **A hash of the whole file.** It would be computed from the file on disk at
  connection time, not from the code that is running; the cdhash comes from
  the kernel-validated process.
- **Signing both with a shared key.** A signing identity cannot be used in a
  sandboxed Nix build, and a key baked into the build would be public.
- **Declaring the app's CLI the only supported CLI on macOS**, with the
  standalone `ah` handing daemon-backed commands to
  `/Applications/Agent Harbor.app`. The pinned CLI would then run whatever
  revision the app happens to be, and it would fail on a host without the
  app.

The trust is one-directional. A standalone `ah` cannot record the app (the
app is built from it), so if the daemon is the standalone `ah`, for example a
nix-darwin `services.agent-harbor` daemon, it still accepts only itself, and
the app's bundled CLI is refused credentials by it. A team-signed daemon
(after Developer ID re-signing) ignores the record and requires its team.

**The signed fleet app**
([PKG-REQ7](#pkg-req7-the-fleets-pinned-macos-app-is-developer-id-signed-and-notarized-in-ci-then-moves-to-electron-44-statusapproved)).
Re-signing changes the cdhash of every Mach-O file it signs, and the record is
a sealed resource of the bundle, so a record written by the Nix build would
not describe what the fleet installs, and editing it afterwards would break
the bundle's seal. The record of the fleet's app is therefore produced in the
CI signing step or after it: it is written before the step seals the bundle's
resources, and names the executable path and cdhash of the CLI as it is
installed beside the signed app on a fleet Mac. ☐ Not implemented, and open
until the signing job is specified: the bundled daemon of a team-signed app
requires its team and ignores the record (above), so the fleet's standalone
`ah`, which the pin installs ad-hoc signed, is refused by it unless that `ah`
is signed with the same identity in the same CI step (it then needs no record)
or the daemon's rule is changed to honour the record next to a team. The
decision of 2026-11-21 names the app only.
_Settled 2026-11-22_ by the operator
([PKG-REQ9](#pkg-req9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved), items 5, 8 and 10): the same CI step signs
and notarizes the standalone `ah` with the team identity, and the daemon's
rule is not changed. The step signs that `ah` first and then writes the
record, naming `/Library/Application Support/Agent Harbor/fleet-cli/<revision>/bin/.ah-wrapped`
and the cdhash of the signed file, before it seals the app. The team-signed
daemon admits the signed `ah` by its team and still ignores the record. The
record stays accurate for the bytes the fleet installs. ☐ Not implemented.

**One version.** The app and the CLI derivations carry the same version,
the Cargo workspace version (`agentHarborVersion` in
[`nix/packages.nix`](../nix/packages.nix)), which `ah --version` reports.
The release bump moves it together with `electron-app/package.json`, from
which electron-builder stamps the DMG; `nix/macos-app.nix` fails evaluation
if the two differ.

**Installing the pair.** Build both from the same revision, put the CLI on
`PATH` through the profile (or nix-darwin's `environment.systemPackages`),
and copy the app as above:

```bash
rev=<revision>
nix profile install "github:agent-harbor/agent-harbor/$rev#ah"
nix build "github:agent-harbor/agent-harbor/$rev#agent-harbor-macos-app" --out-link /tmp/agent-harbor-app
sudo rm -rf "/Applications/Agent Harbor.app"
sudo ditto "/tmp/agent-harbor-app/Applications/Agent Harbor.app" "/Applications/Agent Harbor.app"
cat "/Applications/Agent Harbor.app/Contents/Resources/cli/same-build-cli"
```

The record's `executable=` line must be the target of the `exec` line in
`$(command -v ah)` (the wrapper). Moving the pin means updating both;
until then the daemon from the new app refuses the old CLI, and the other
way round.

#### Verification of the Nix-Built App

On Linux, the flake checks `macos-app-scripts` and `macos-app-darwin-eval`
cover two things. The assembly and dylib-closure scripts are unit-tested
against a synthetic Electron.app and stub Mach-O tools
([`scripts/test_assemble_macos_app.py`](../scripts/test_assemble_macos_app.py)).
The `aarch64-darwin` derivation is also checked to evaluate, which catches a
missing Electron hash or drift from `electron-builder.yml`. The eval check
also asserts that the app passes `--same-build-cli` the `.ah-wrapped` path of
`packages.aarch64-darwin.ah` of the same evaluation and depends on that
derivation, and that the app and the CLI derivations carry one version. The
script tests compute the cdhash of synthetic signed Mach-O files and cross-check
the parser against `rcodesign` on a file `rcodesign` signed. The same check
asserts, at evaluation time and without import-from-derivation, that the
darwin `ah` and the app's CLI derivation pass an rpath to their
`ORT_LIB_LOCATION` to the linker. The script tests cover both an
`@rpath/libonnxruntime.<ver>.dylib` dependency resolved through `LC_RPATH` and
one that no `LC_RPATH` resolves. A Mac build must still confirm the remaining
parts:

- `nix build .#agent-harbor-macos-app` succeeds, which includes building the
  `ah`, `llm-api-proxy` and `ah-fs-snapshots-daemon` binaries and the dylib
  closure guard;
- `codesign --verify --deep --strict` accepts the bundle;
- `otool -L` on every Mach-O file under `Contents/Resources/cli/` shows no
  `/nix/store` path;
- `otool -l result/bin/.ah-wrapped` on the darwin `ah` package lists an
  `LC_RPATH` to the Nix `onnxruntime` lib dir, and that `ah` runs with no
  `DYLD_*` variable set;
- the copied app launches from `/Applications` and starts `ah webui` from
  `Contents/Resources/cli/ah`;
- the `cdhash=` in `Contents/Resources/cli/same-build-cli` equals the
  `CDHash=` that `codesign -dvvv` prints for the standalone `ah`'s
  `bin/.ah-wrapped`, and, with the bundled daemon running, the standalone
  `ah credentials status` succeeds while a copy of `.ah-wrapped` elsewhere is
  refused.

### CLI Symlink

On first launch, the host app offers to create `/usr/local/bin/ah` as a stable
launcher. The launcher resolves the active user payload under
`~/Library/Application Support/Agent Harbor/current` and then execs that
version's `bin/ah`. It must not point directly at
`/Applications/Agent Harbor.app/Contents/Resources/cli/ah`, because replacing
or deleting the app bundle would then invalidate active runners. This requires:

- User consent (dialog with admin privilege escalation via `osascript`)
- App must be running from `/Applications/` (not Downloads or a build directory)
- Preference stored in UserDefaults to avoid repeated prompts

Implementation: `apps/macos/AgentHarbor/AgentHarbor/CLISymlinkHelper.swift`

### LaunchDaemon Installation

The `ah-fs-snapshots-daemon` is **required** for sandbox functionality on macOS (chroot
operations require root privileges). The daemon installation follows a pattern similar to
Docker Desktop and Tailscale: install a privileged helper on first use with user consent.

#### Architecture Decision

**Chosen Approach:** Self-installing daemon with osascript privilege escalation

- **Alternative 1 (SMAppService)**: Modern macOS 13+ framework, but requires Swift/Objective-C
  code and significant complexity for Electron apps.
- **Alternative 2 (electron-sudo package)**: Third-party npm dependency with maintenance risk.
- **Chosen approach**: Daemon binary includes `install` subcommand; Electron app uses
  `osascript` to request privileges (same pattern as CLI symlink helper).

**Rationale:**

- Minimal dependencies (no third-party packages)
- Consistent with existing CLI symlink implementation
- User sees standard macOS authentication dialog
- Works across all macOS versions (not limited to 13+)
- Self-contained: all installation logic in the daemon binary

#### Installation Flow

**1. Daemon Binary Capabilities**

The `ah-fs-snapshots-daemon` binary provides these subcommands:

```bash
# Install the LaunchDaemon (requires root via sudo)
ah-fs-snapshots-daemon install

# Uninstall the LaunchDaemon (requires root via sudo)
ah-fs-snapshots-daemon uninstall

# Check installation status (no root required)
ah-fs-snapshots-daemon status

# Run as daemon (invoked by launchd)
ah-fs-snapshots-daemon start
```

**The `install` subcommand performs these steps:**

1. Verify it's running from `/Applications/Agent Harbor.app/Contents/Resources/cli/`
2. Stage `ah-fs-snapshots-daemon` and any privileged helper resources into:

   ```bash
   /Library/Application Support/Agent Harbor/privileged/versions/<version>/
   ```

   The directory is root-owned and not removed by app-bundle replacement.
   The daemon is copied from the bundle's `cli/ah-fs-snapshots-daemon`, the
   one binary both macOS bundles ship (each bundle is one architecture, so
   there is no arch-suffixed copy), to `bin/ah-fs-snapshots-daemon`, with the
   bundle's loader-relative dylib closure `cli/lib`, when there is one, as
   `bin/lib`. `install` never writes inside the app bundle: the bundle is
   signed, and a changed file in it makes `codesign --verify --deep --strict`
   reject it (PKG-REQ7 item 3, PKG-REQ8). <!-- Amended 2026-11-23 with the
   fix of issues/2026-11-23-the-privileged-daemons-macos-installer-needs-an-arch-suffixed-binary-no-bundle-ships-and-rewrites-the-signed-bundle.org:
   the installer replaced the bundle's daemon with a symlink to an
   arch-suffixed file no bundle ships. M4-A1 (this § LaunchDaemon
   Installation as amended by BPP-M4 (c), 4bfae60bc24: the copy without an
   arch suffix with cli/lib, no write inside the signed bundle, bootout of a
   loaded daemon before the bootstrap, a failed start fails the install,
   older staged versions removed, the corrected security note):
   Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2). -->

   _Approved 2026-12-04 by ZK (BPP 2026-12-04 item 1)._ The
   installer installs only a copy it verified, in a place the user cannot
   change. `/Applications` is writable by the user, so a check of the bundle
   followed by a copy out of it leaves a window in which code running as that
   user can swap the file. The installer therefore:
   - refuses to run unless it is itself signed by a team: the running
     installer's CDHash and team are read from the kernel (`csops(2)`
     `CS_OPS_CDHASH`, `CS_OPS_TEAMID`), which describes the image it mapped,
     not the file on disk. An ad-hoc or unsigned installer (the ad-hoc Nix app)
     installs nothing;
   - refuses when any existing directory above the privileged store, or above
     `/Library/LaunchDaemons`, is not a directory owned by root or is writable
     by group or others;
   - copies the daemon, the `cli/lib` closure and the bundle's plist into
     `privileged/versions/.<version>.staging-<pid>/`, created mode 0700 and
     owned by root. Each file is opened with `O_NOFOLLOW` and must be a
     regular file. A closure link is copied only when its target is a sibling
     file name; one that names a path (absolute, or with `..`) is refused;
   - verifies the copy there: the daemon and every dylib pass
     `codesign --verify --strict` and are signed by the running installer's
     team; the daemon's CDHash equals the running installer's (the installer
     _is_ the bundle's signed daemon, step 1, so this is the bundle's signed
     CDHash as the deploy checked it); the plist is byte-for-byte the plist
     the installer was built with (`electron-app/build-resources/daemons/`,
     embedded at compile time), so a plist changed in the bundle (an added
     `EnvironmentVariables`, for example) never reaches
     `/Library/LaunchDaemons`;
   - only then makes the copy mode 0755, renames it to `versions/<version>`
     and installs the plist from it. On any refusal the staging directory is
     removed and nothing else has changed: no `current` switch, no plist and
     no `launchctl` call.

3. Atomically update the privileged `current` pointer.
4. Copy plist from app bundle to system location. The plist `ProgramArguments`
   point at the privileged stable launcher or current pointer, not directly at
   the app bundle:
   ```bash
   cp "/Applications/Agent Harbor.app/Contents/Resources/daemons/com.agentharbor.daemon.plist" \
      /Library/LaunchDaemons/
   chmod 644 /Library/LaunchDaemons/com.agentharbor.daemon.plist
   chown root:wheel /Library/LaunchDaemons/com.agentharbor.daemon.plist
   ```
5. Create log directory:
   ```bash
   mkdir -p /Library/Logs/AgentHarbor
   chmod 755 /Library/Logs/AgentHarbor
   ```
6. Bootstrap the LaunchDaemon (modern approach):
   ```bash
   launchctl bootstrap system /Library/LaunchDaemons/com.agentharbor.daemon.plist
   ```
   Falls back to legacy `launchctl load` on older macOS versions. A daemon
   that is already loaded is booted out first
   (`launchctl bootout system/com.agentharbor.daemon`, waiting until launchd
   has dropped it), so a reinstall runs the newly staged version and plist;
   `bootstrap` of a loaded service only answers "already loaded".
7. Wait until launchd runs the daemon and its socket exists (verify
   successful start); a daemon that does not run within 30 seconds fails
   the install. Then remove the other versions under
   `privileged/versions/`, which nothing runs any more.
8. Exit with code 0 on success, non-zero on failure with descriptive stderr

**2. Electron App Detection and Installation**

**Trigger points:**

- On first launch (check during app initialization)
- When sandbox features are accessed but daemon is not running
- Manual trigger via Settings → Advanced → "Install Sandbox Daemon"

**Detection logic:**

```typescript
async function isDaemonInstalled(): Promise<boolean> {
  // Check if plist exists
  const plistExists = existsSync('/Library/LaunchDaemons/com.agentharbor.daemon.plist');

  // Check if daemon is running (socket exists)
  const socketPath = join(
    os.homedir(),
    'Library/Caches/agent-harbor/run/ah-fs-snapshots-daemon.sock',
  );
  const socketExists = existsSync(socketPath);

  return plistExists && socketExists;
}
```

**Installation prompt:**

When daemon is not installed, the Electron app shows a dialog:

```
Title: "Agent Harbor Requires Sandbox Daemon"

Message:
Agent Harbor uses a privileged daemon to provide secure sandboxed
workspaces. This is a one-time setup that requires your password.

The daemon:
• Runs in the background (started automatically by macOS)
• Provides isolated filesystem environments for AI agents
• Requires administrator privileges (similar to Docker Desktop)

[Learn More]  [Not Now]  [Install Daemon]
```

**Installation execution:**

```typescript
async function installDaemon(): Promise<void> {
  const daemonPath = resolveDaemonBinaryPath();
  const shellCmd = `"${daemonPath}" install`;

  // Use osascript to request admin privileges (same as CLI symlink helper)
  const escapedCmd = shellCmd.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const osaArgs = ['-e', `do shell script "${escapedCmd}" with administrator privileges`];

  try {
    execSync(`osascript ${osaArgs.map(a => `'${a}'`).join(' ')}`, {
      stdio: 'pipe',
      timeout: 120_000, // 2 minutes for user to authenticate
    });

    // Verify installation succeeded
    await waitForDaemonSocket(30_000); // 30s timeout

    showSuccessDialog();
  } catch (error) {
    handleInstallationError(error);
  }
}
```

**Error handling:**

- **User cancelled**: Log and return silently (don't nag)
- **Installation failed**: Show error dialog with troubleshooting steps
- **Daemon won't start**: Show logs location and suggest manual verification

**3. User Preference Storage**

Store installation state in `electron-store`:

```typescript
interface DaemonConfig {
  installationAttempted: boolean; // User saw the prompt
  installationSucceeded: boolean; // Daemon was successfully installed
  userDeclined: boolean; // User clicked "Don't Ask Again"
  lastCheckTime: string; // ISO timestamp of last status check
}
```

**4. Uninstallation**

When user uninstalls Agent Harbor (drags to Trash), the daemon remains installed.
This is intentional for safety (avoid breaking active sessions). The user-level
and privileged activation stores also remain until the user runs explicit
cleanup or uninstallation commands and no active runner references them.

**Manual uninstallation:**

```bash
# Via daemon binary
sudo /Applications/Agent\ Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon uninstall

# Or manually
sudo launchctl bootout system /Library/LaunchDaemons/com.agentharbor.daemon.plist
sudo rm /Library/LaunchDaemons/com.agentharbor.daemon.plist
```

**Settings UI option:** "Uninstall Sandbox Daemon" button in Settings → Advanced
(uses same osascript privilege escalation to call `daemon uninstall`)

#### Security Considerations

**Privilege escalation safety:**

- Installation only works when app is in `/Applications/` (prevent malicious copies)
- Daemon binary verifies its own path before installing
- LaunchDaemon plist has a hardcoded path to the root-owned staged copy
  (`privileged/current/bin/ah-fs-snapshots-daemon`), which a user cannot replace
- _Approved 2026-12-04 by ZK (BPP 2026-12-04 item 1)._ What root installs is
  verified after it was copied out of the user-writable bundle, inside a
  root-only staging directory: the running installer's team and CDHash, the
  copy's strict signature, team and CDHash, every dylib's signature and team,
  and the plist's bytes (step 2 above). A file changed in the bundle between
  the deploy's check and the copy is refused, not installed
- osascript shows standard macOS authentication dialog (user sees what's being run)

**Daemon safety:**

- Runs as root but immediately drops privileges after chroot
- Communicates via Unix socket with user-specific permissions
- No network access (loopback only if needed for sandbox networking features)
- Logs all privileged operations to system logs

#### Implementation Files

| File                                                                | Purpose                              |
| ------------------------------------------------------------------- | ------------------------------------ |
| `crates/ah-fs-snapshots-daemon/src/install.rs`                      | Install/uninstall/status subcommands |
| `electron-app/src/main/daemon-installer.ts`                         | Electron app installation logic      |
| `electron-app/build-resources/daemons/com.agentharbor.daemon.plist` | LaunchDaemon configuration           |
| `docs/macOS-Daemon-Installation.md`                                 | User-facing documentation            |

#### Testing Strategy

**Unit tests:**

- Daemon `install` subcommand logic (mock filesystem/launchctl)
- Electron detection logic

**Integration tests:**

- Full installation flow on clean macOS VM
- Verify daemon socket appears after installation
- Test uninstallation cleanup

**Manual testing:**

- Test on macOS 12, 13, 14, 15 (launchctl compatibility)
- Test with SIP enabled/disabled
- Test installation failure scenarios (disk full, permissions denied)

---

## First-Run Onboarding and Setup Wizard

**Complete Specification:** See [User-Onboarding.md](User-Onboarding.md).

Agent Harbor provides onboarding wizards for initial configuration (selecting terminal multiplexer, configuring AI agents, importing credentials). Most onboarding steps are performed automatically during installation (e.g., daemon installation, FSKit extension activation on macOS), while others require user interaction (e.g., agent credential setup).

### Installed Services vs. Activated Modes

Agent Harbor draws a hard line between **installing** a service and **activating
a mode of it**, and packaging owns only the first half.

**Installed at install time, using privileges the installer already has:**

| Artifact                                                      | Scope              | Shipped state                                                                                       |
| ------------------------------------------------------------- | ------------------ | --------------------------------------------------------------------------------------------------- |
| `ah-fs-snapshots-daemon` (LaunchDaemon / systemd system unit) | System             | Installed; enabled where the platform requires it for sandboxing                                    |
| Enrollment-daemon unit (`ah-enrollment-daemon`)               | System             | Installed **dormant** — activated by `ah login service enable`                                      |
| VM-image units (`ah-bootstrap`, TTL guard)                    | System             | Image-only; see [Cloud-VM-Base-Images.md](Cloud-VM-Base-Images.md)                                  |
| Unified server plist (`com.agent-harbor.server`)              | System or per-user | Installed by `ah server install` for shared/production hosts                                        |
| Per-user startup service (see below)                          | Per-user           | Installed **and registered to start at login**; it starts a daemon only when _run at startup_ is on |

The installer pays the privilege cost **once**, at a moment the user has already
consented to it. Nothing after install may re-open that dialog for a
convenience feature.

**The per-user startup service.** Installing Agent Harbor always registers the
per-user startup service, with the same identity everywhere, so every installer
and `ah server autostart` manage one and the same job
(product-owner decision of 2026-11-04):

| Platform | Registration                                                                                                                                                                      |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Linux    | `systemd --user` unit `agent-harbor-daemon.service`, `WantedBy=default.target`, `Restart=on-failure` bounded by `StartLimitIntervalSec=300`/`StartLimitBurst=5`                   |
| macOS    | LaunchAgent labelled `com.agent-harbor.daemon`, `RunAtLoad`, restarted only after a failure (`KeepAlive = { SuccessfulExit = false; }`), at most every 300 s (`ThrottleInterval`) |
| Windows  | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value `Agent Harbor`                                                                                                         |

The service runs `ah server start --no-access-point-loop --at-startup`
([CLI/server.md](CLI/server.md) § `ah server start`). Registering it decides
nothing: the service reads the user's **run at startup** setting
(`daemon.autostart`, [Configuration.md](Configuration.md)) and, when it is
off, exits with status 0 at once, without starting a daemon or enrolling the
machine. The user decides by turning the setting on, in onboarding, the
settings screens, or `ah server autostart enable`, and can change it at any
time without reinstalling. A machine that never ran onboarding has the setting
off, so nothing starts and nothing enrolls until the user launches the app or
an `ah` command.

On NixOS, the per-user service's `PATH` **MUST** let the daemon find `git` and
`ssh`, and **MUST** include the user's and the system's profile directories.
The daemon starts these tools by name, and the sessions it launches and the
successor of a hand-over inherit its `PATH`
([Live-Upgrades.md § OD-18](Live-Upgrades.md#od-18-the-path-part-of-the-daemon-identity)).
A service manager's minimal default `PATH` does not meet this.

An installer that registers the service records who owns it in the unit's or
LaunchAgent's environment, as `AH_STARTUP_SERVICE_MANAGER=<installer>` (the Nix
modules use `home-manager`, `nixos` and `nix-darwin`). `ah server autostart`
then reports the registration as managed by that installer and never rewrites
or removes it; the installer's next activation is what updates it.

| Channel                                      | Who registers the startup service                                                                                                                                                          |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Home Manager module                          | `programs.agent-harbor` (`enableDaemon`, Linux), into `~/.config/systemd/user`, taking over a unit `ah server autostart` wrote at that path (`force` on the unit and its wants link)       |
| NixOS module                                 | `services.agent-harbor.user-daemon` (`enableService`), as a system-wide user unit                                                                                                          |
| nix-darwin module                            | `services.agent-harbor` (`enableLaunchAgent`), into the primary user's LaunchAgents                                                                                                        |
| deb/rpm, DMG/Homebrew, Windows installer     | The package **MUST** register it at install; until each does, the first `ah server autostart enable` or `disable` (onboarding calls one of them) registers it under the user's own profile |
| Any other install (tarball, `cargo install`) | `ah server autostart enable` or `disable`, or onboarding, under the user's own profile                                                                                                     |

**Activated later, without privileges:**

| Mode                                    | What activation actually does                                                                                                                                                      |
| --------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Run at startup                          | Sets `daemon.autostart`. The startup service is already registered; `ah server autostart enable` or `disable` registers it first where no installer did, which needs no elevation. |
| Accept remote tasks                     | Sets a config key and a row in `enrollments.toml`. There is no unit at all.                                                                                                        |
| Quick-launch shortcuts, always-on voice | Config keys read by the Tier-1 launcher.                                                                                                                                           |

Packaging requirements that follow:

- A package **MUST** register the per-user startup service, and **MUST NOT**
  turn _run at startup_ on, enable a per-user unit that starts a daemon
  unconditionally, or enroll the machine with any server.
  Whether the daemon runs at startup and whether the machine enrolls are user
  decisions made in onboarding or settings; a package that pre-made them would
  remove the consent the checkbox exists to obtain.
- A package **MUST NOT** leave a system-scope unit enabled whose activation is a
  policy choice (the enrollment daemon is the standing example: shipped, dormant,
  activated by an explicit command).
- Uninstall **MUST** remove the per-user startup service it registered, and the
  one `ah server autostart` registered for the uninstalling user, since nothing
  else will.

The mode model, the defaults, and the CLI switches are specified in
[Auto-Daemonization.md](Auto-Daemonization.md) §_Resident modes_ and
[CLI.md](CLI.md) (`ah server autostart`, `ah server remote-tasks`); the
onboarding presentation is in [User-Onboarding.md](User-Onboarding.md).

### Packaging-Specific Requirements

**macOS DMG:**

- Bundle Electron onboarding wizard module (`electron-app/src/main/onboarding-wizard/`)
- Include daemon installer for GUI access
- Bundle FSKit extension activation utility

**Linux Packages:**

- Include systemd unit file in `.deb`/`.rpm` packages
- Install `ah-core` crate (contains shared onboarding logic)
- Ensure `ah onboard` CLI command available post-install

**Install Scripts:**

- Automated daemon installation during scripted installs
- macOS: Prompts to launch GUI app after installation
- See §Install Script Specification for complete behavior

**Homebrew:**

- The cask installs the DMG's app, so it gets the app's onboarding. The CLI-only
  formula is retired ([What Goes in the DMG vs. What's Separate](#what-goes-in-the-dmg-vs-whats-separate)).

- Add `test_macos_daemon_installation` to `scripts/test-install.sh`
- Verify daemon binary is invoked with `install` subcommand
- Verify launchctl shows daemon as running after script completes

### Implementation Files

| File                                                | Purpose                                     |
| --------------------------------------------------- | ------------------------------------------- |
| `crates/ah-cli/src/onboard/mod.rs`                  | CLI onboarding command entry point          |
| `crates/ah-cli/src/onboard/detection.rs`            | Tool detection logic (multiplexers, agents) |
| `crates/ah-cli/src/onboard/wizard.rs`               | Ratatui wizard UI                           |
| `crates/ah-cli/src/onboard/config_writer.rs`        | Config file persistence                     |
| `crates/ah-core/src/onboard.rs` (future)            | Shared onboarding orchestration             |
| `crates/ah-rest-server/src/onboard.rs` (future)     | REST API endpoints for onboarding           |
| `electron-app/src/main/onboarding-wizard/` (future) | Electron wizard implementation              |
| `install/install-nix.sh`                            | Install script with macOS daemon setup      |

### Milestones

See ../milestones/Packaging.plan.org:

- **M27**: Install Script macOS Daemon Integration
- **M28**: Centralize Onboarding Logic in ah-core
- **M29**: REST API Endpoints for Onboarding Operations
- **M30**: Electron Multi-Step Onboarding Wizard

---

## Install Script Specification

**Canonical Script:** `install/install.sh`, with `install/install-native.sh` and `install/lib/common.sh`. It is the only install script in the repository. `scripts/bundle-install-script.sh` bundles it into the one file served at `https://install.agent-harbor.com` (also `/install.sh`): a POSIX `sh` entry, then the bash installer unchanged, so `curl -fsSL https://install.agent-harbor.com | sh` works under dash and busybox `sh` as well as bash. Without bash, the entry offers to install it on Alpine (`apk add bash`, with the installer's confirmation) and otherwise stops before any change, saying what to install. The bundle's dispatcher is `install/install.sh`'s own.

**Windows script:** `install/install.ps1`, a separate PowerShell script, served
at `https://install.agent-harbor.com/windows` (also `/install.ps1`) and run as
`irm https://install.agent-harbor.com/windows | iex`. It shares no code with
the POSIX bundle; its behaviour follows the same principles below, and
[Windows Install Script](#windows-install-script) specifies it.

The install script provides automated setup via `curl | sh`. The host decides what it does: on Linux it installs the native packages with the system package manager, on NixOS it prints how to enable the NixOS module of the `agent-harbor/nixpkgs` fork and installs nothing, and on macOS it installs the DMG ([Installation Method Selection](#installation-method-selection)).

The script is an implementation of this specification—when this spec changes, the script implementation changes in response.

### Publishing the install script

The script pins the release keys it checks (`packaging/keys/`, served as
`agent-harbor-archive-keyring.asc` at the APT and YUM roots) and fetches them
from the repositories it points at. A live script that names a key the
repositories do not serve yet breaks every repository install. So:

- **The install script goes live only after every repository it points at
  serves the keys it checks.** A release builds the bundle early (job
  `generate-install-script`, which also refuses internal fleet host names in
  it), and deploys it to `install.agent-harbor.com` and purges the cache in a
  later job (`deploy-install-script`) that runs only when the repository upload
  (`build-and-upload-repos`) and the release's fleet-name gate
  (`release-fleet-names-gate`) have succeeded, and never on a dry run.
- **If the release fails before that point, the previous install script stays
  live.** Nothing in a failed release changes `install.agent-harbor.com`.
- The bundler runs with every tool it needs brought by the job, never from
  the runner's own `PATH`: the release runners carry no `python3`. The job
  runs it under `nix shell --inputs-from .`, with `python3` for the pinned
  key fingerprints and `powershell` for the Windows script.
- A job's steps work on every runner its labels can reach. The generic
  `[self-hosted, linux, x64]` labels match NixOS runners (nix, no `python3`,
  possibly no C++ compiler) and the ephemeral pool (no nix). The distro test
  harness takes `python3` from `scripts/with-python3.sh`: the flake's where nix
  exists, else the runner's, else a `::error::` naming both. No top-level
  Justfile assignment needs a tool a runner may lack, since `just` evaluates
  them before every recipe.
- Every release job that needs nix (it runs `nix`, `just` or
  `scripts/ci-reclaim-nix-store.sh`, or uses a setup-nix action) asks for a
  runner that has nix: `nixos` on Linux, `nix-darwin` on macOS. A job on a fresh
  runner (`ephemeral`, `eph-linux-*`) installs nix itself with the setup-nix action
  (`tests/release_runs_on_nixos_contract.py`).

_design choice, agent-upgrades 2026-12-16; the operator may overrule_

### Design Principles

- **One route per host**: The host decides the route (native packages, the NixOS module, or the DMG); there is no method prompt
- **Leverage existing sudo**: Use `sudo` for system-level tasks to minimize redundant privilege prompts
- **Platform-aware**: Adapt behavior based on OS (Linux vs macOS) and chosen method
- **Idempotent**: Safe to run multiple times. An existing installation is detected, and re-running offers to upgrade it; `--yes` upgrades
- **Inspectable**: `--dry-run` prints every command that would change the system, in order, and changes nothing
- **Graceful degradation**: If optional components fail, continue installation with warnings
- **Clear next steps**: Guide user to appropriate onboarding flow after installation

### Installation Method Selection

| Host                                                                                                                                     | Route                                                                                                                    |
| ---------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ |
| Linux x86_64 that is not NixOS, whether or not it has Nix                                                                                | [Native Installation Flow](#native-installation-flow)                                                                    |
| NixOS                                                                                                                                    | [NixOS and Hosts with Nix](#nixos-and-hosts-with-nix): prints the module configuration, installs nothing                 |
| macOS on Apple Silicon                                                                                                                   | [macOS (DMG/App Bundle)](#macos-dmgapp-bundle)                                                                           |
| Windows 10 22H2 or later, Windows 11, Windows Server 2022 or later, on x64, or on arm64 once arm64 is released                           | [Windows Install Script](#windows-install-script): the signed MSI from channel 3                                         |
| Linux on another architecture, an unsupported distribution, an Intel Mac, an older Windows or Windows on arm64 (until arm64 is released) | Stops before any change and prints the routes that exist ([Native Installation Flow](#native-installation-flow), step 1) |

The POSIX script run on Windows, under Git Bash, MSYS2 or Cygwin (`uname -s`
`MINGW*`, `MSYS*` or `CYGWIN*`), installs nothing: before any change, and
before it looks for bash, it stops with exit status 1 and prints
`On Windows, run in PowerShell: irm https://install.agent-harbor.com/windows | iex`.

<!-- IS-M11, the draft's Hosting item 6 (bpp-is-m11-powershell-installer-spec-draft.md
§3), with Cygwin added. Amendment AM2 (exit status 1 and the PowerShell line),
approved by Zahary Karadjov on 2026-11-25 (bpp-answers-2026-11-25.md). -->

**Options:**

```bash
curl -fsSL https://install.agent-harbor.com | sh                                   # the route for this host
curl -fsSL https://install.agent-harbor.com | sh -s -- --yes                       # no prompts (automation)
curl -fsSL https://install.agent-harbor.com | sh -s -- --dry-run                   # print the commands, change nothing
```

`--version <version>` selects the DMG on macOS. The Linux repositories carry only the current
release, so on Linux any value other than `latest` stops with exit status 2 before any change. On
every platform, a value that is neither `latest` nor a release version such as `0.6.17` or
`v0.6.17` (a path, a URL, a shell metacharacter) stops with exit status 2 before any command runs
(approved with A13, 2026-11-20, Zahary Karadjov).

`--native` and `--auto`, the former method names, are accepted and change nothing. `--nix`,
`--with-agents`, `--without-agents` and `INSTALL_MODE=nix` belonged to the retired Nix route
(operator decision 2026-11-19): the script refuses them with exit status 2 before any change and
prints the route this host takes. On NixOS it prints the module configuration first, then refuses
the option with exit status 2 (operator decision 2026-11-20, Zahary Karadjov).

`--full`, `--cli-only`, `--fs-only`, `--skip-verify` and `--no-color` were dropped (operator
decision 2026-11-20, Zahary Karadjov). The script refuses each with exit status 2 before any change,
saying `<option> is no longer supported`, what to use instead and `Nothing was installed.`:
for `--full`, that the script always installs `agent-harbor`; for `--cli-only`, that the CLI is
part of `agent-harbor`; for `--fs-only`, `apt install agent-harbor-fs` (or the host's package
manager); for `--skip-verify`, that verification always runs; for `--no-color`, `NO_COLOR=true`.
The environment variable `SKIP_VERIFY` went with `--skip-verify`.

`--variant` was retired when Agent Harbor became one package (operator decision 2026-11-21,
Zahary Karadjov). `--variant agent-harbor` and `PACKAGE_VARIANT=agent-harbor` are accepted and
change nothing. Any other value, `agent-harbor-cli` and `agent-harbor-fs` included, and `--variant`
with no value, exit with status 2 before any change, saying `--variant <value> is no longer
supported: Agent Harbor is one package, agent-harbor, which this script installs` (for
`agent-harbor-fs`, it adds `install agent-harbor-fs with the package manager for filesystem mounts
only`) and `Nothing was installed.`

---

### NixOS and Hosts with Nix

Agent Harbor's Nix packaging is the `agent-harbor` package and the NixOS module
`services.agent-harbor` in the public fork `agent-harbor/nixpkgs`
([channel 10](#public-release-channels)). The module, not a profile install, sets up what Agent
Harbor needs from the system: the socket-activated `ah-fs-snapshots-daemon` (socket
`/run/agentharborfsd/ah-fs-snapshots-daemon`, restricted to the group in
`services.agent-harbor.snapshotDaemon.accessGroup`, default `agent-harbor`), installed-version
activation, and FUSE `allow_other`. The install script therefore installs nothing with Nix. Its
former `--nix` route installed a store path with a hand-written unit and never the system services
(operator decision 2026-11-19, Zahary Karadjov).

1. **NixOS** (`ID=nixos` in `/etc/os-release`). The script changes nothing, prints the following
   and exits 0:

   ```
   Agent Harbor on NixOS comes from the NixOS module of the agent-harbor/nixpkgs fork.
   This installer changes nothing on NixOS. In your flake:

     inputs.nixpkgs.url = "github:agent-harbor/nixpkgs/nixos-<release>-agent-harbor";

   and in your NixOS configuration:

     nixpkgs.config.allowUnfree = true;   # the agent-harbor package is unfree
     services.agent-harbor.enable = true;
     services.agent-harbor.snapshotDaemon.allowedUsers = [ "<user>" ];

   Then run: sudo nixos-rebuild switch
   Branches and updates: https://github.com/agent-harbor/nixpkgs#installing
   ```

   `<release>` is the host's `VERSION_ID` when the fork has a `nixos-<VERSION_ID>-agent-harbor`
   branch (an anonymous HEAD request), else `unstable`. `<user>` is the invoking user
   (`SUDO_USER`, else `USER`). The snapshot daemon operates only on the datasets and paths listed
   in `snapshotDaemon.allowedZfsDatasets` and `allowedBtrfsPaths`, which are empty (deny-all) by
   default. `[status:approved]` An `allowedZfsDatasets` element may also be an attribute set
   `{ dataset; users; groups; }` that only the named users and groups may use, while a string keeps
   meaning every member of the access group
   ([Privileged-Daemon.md § Per-principal ZFS dataset scoping](Sandboxing/Privileged-Daemon.md#per-principal-zfs-dataset-scoping)).

2. **Any other Linux host, whether or not it has Nix**: the
   [Native Installation Flow](#native-installation-flow). The native packages bring the system
   services (the `ah-fs-snapshots-daemon` systemd units, the `agent-harbor` group, the approval
   polkit action, activation hooks) and upgrade with the system package manager. A Nix profile
   install brings none of them. A Nix user who wants only the CLI in a profile can install the
   fork's package themselves
   (`NIXPKGS_ALLOW_UNFREE=1 nix profile install --impure github:agent-harbor/nixpkgs/nixpkgs-unstable-agent-harbor#agent-harbor`);
   the script does not offer it.

3. **macOS**: the [DMG](#macos-dmgapp-bundle), whether or not the host has Nix.

4. **Retired options.** `--nix`, `--with-agents`, `--without-agents` and `INSTALL_MODE=nix` exit
   with status 2 before any change and name the route above that applies. On NixOS they print the
   configuration of item 1 first, then exit with status 2 (operator decision 2026-11-20, Zahary
   Karadjov).

---

### Native Installation Flow

Every host that is not NixOS takes this flow ([Installation Method Selection](#installation-method-selection)). Its steps depend on the platform and the package manager.

#### Linux (APT/DNF/YUM/APK/Pacman)

1. **Detect the host** from `uname -m`, `/etc/os-release` and `PATH`.
   - Architecture: `x86_64` only. The repositories carry no other architecture.
   - Distribution family: `ID`, then each word of `ID_LIKE`, then the first of `apt-get`, `dnf`,
     `yum`, `pacman`, `apk` on `PATH`, then `/etc/debian_version`, `/etc/redhat-release`,
     `/etc/alpine-release`:

     | Family | `ID` or `ID_LIKE` word                                                                       | Package manager                                       |
     | ------ | -------------------------------------------------------------------------------------------- | ----------------------------------------------------- |
     | Debian | `debian`, `ubuntu` (so Linux Mint, Pop!\_OS, elementary OS, Zorin OS, Raspberry Pi OS, Kali) | `apt`                                                 |
     | Fedora | `fedora`                                                                                     | `dnf`                                                 |
     | RHEL   | `rhel`, `centos`, `rocky`, `almalinux`, `ol`, `amzn`                                         | `dnf`, else `yum`                                     |
     | Arch   | `arch` (so Manjaro, EndeavourOS)                                                             | `pacman`                                              |
     | Alpine | `alpine`                                                                                     | `apk`                                                 |
     | NixOS  | `nixos`                                                                                      | [NixOS and Hosts with Nix](#nixos-and-hosts-with-nix) |

   - openSUSE and SLES (`suse`) are not supported: the `.rpm` packages depend on Fedora package
     names.
   - On an unsupported architecture or distribution the script stops with exit status 1 before
     any change, and prints the routes that exist: the portable tarball
     `https://downloads.agent-harbor.com/linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz`
     (x86_64), and on NixOS the module.

2. **Check for an existing installation** of `agent-harbor` (`dpkg-query`, `rpm -q`,
   `pacman -Q`, `apk info -e`). An `agent-harbor-fs` alone does not count.
   - If it is installed, the script asks "Agent Harbor <version> is installed. Upgrade? [y/N]".
     `--yes` answers yes. With no terminal and no `--yes`, it changes nothing and exits 0.
   - Yes continues with the steps below, which upgrade the installed packages.

3. **Install the prerequisites** that are missing: `ca-certificates`; `curl` when neither `curl`
   nor `wget` is present; and gpg, which checks the repository keyring's fingerprints, when
   it is missing: `gnupg` for APT, `gnupg2` for DNF/YUM. They go through the same
   confirmation as step 4. _Approved 2026-12-12 by ZK (gnupg2 on DNF, with the keyring
   implementation)._

4. **Add the repository and its key.** _Approved 2026-12-11 by ZK (delete SKIP_GPG_CHECK)._ The
   script has no way to skip a key, in production or in a test. A test bundle is built by
   `scripts/bundle-install-script.sh` from a throwaway keys directory, so it pins the throwaway
   keys that sign the test repositories and nothing else. Implemented for APT and DNF/YUM; ☐ not
   yet for Pacman and APK, where `SKIP_GPG_CHECK=true` still marks the unsigned test repository
   trusted until they are signed.
   - APT: `${APT_REPO_URL}/agent-harbor-archive-keyring.pgp`, checked against the pinned
     fingerprints and written to `/usr/share/keyrings/agent-harbor-archive-keyring.pgp` while no
     package owns that path; `/etc/apt/sources.list.d/agent-harbor.list` holds
     `deb [signed-by=/usr/share/keyrings/agent-harbor-archive-keyring.pgp] ${APT_REPO_URL} stable main`
     ([The release key and its keyring package](#the-release-key-and-its-keyring-package)).
   - DNF/YUM: `${YUM_REPO_URL}/agent-harbor-archive-keyring.asc`, checked the same way and written
     to `/etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor` while no package owns it, then
     `/etc/yum.repos.d/agent-harbor.repo` with
     `gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor`, `repo_gpgcheck=1` and
     `gpgcheck=1`: the repository metadata is signed (`repodata/repomd.xml.asc`), and so is each
     package ([RPM package signatures](#rpm-package-signatures)). No `rpm --import`.
   - Pacman (approved 2026-12-11, ☐ not implemented, [Signed Arch and Alpine repositories](#signed-arch-and-alpine-repositories)):
     the script downloads `${ARCH_REPO_URL}/agent-harbor-archive-keyring.asc` and refuses it
     unless every key in it is pinned. It runs `pacman-key --init` if the keyring has no
     local key, then `pacman-key --add` the file and `pacman-key --lsign-key` each pinned
     fingerprint. `/etc/pacman.conf` gains an `[agent-harbor]` section with
     `SigLevel = Required DatabaseRequired` and `Server = ${ARCH_REPO_URL}/$arch`.
   - APK (approved 2026-12-11, ☐ not implemented): the script downloads `${APK_REPO_URL}/keys/<keyname>.rsa.pub` and
     refuses it unless its SHA-256 is pinned. It writes the file to `/etc/apk/keys/`
     under the same name, only while no package owns it (`apk info --who-owns`), and adds
     `${APK_REPO_URL}/v3.19/main` to `/etc/apk/repositories`.
   - The script never writes `SigLevel = Optional`, `TrustAll` or `Never`, never passes
     `--allow-untrusted`, and has no option to skip a key (☐ Pacman and APK not yet).
   - `${APT_REPO_URL}`, `${YUM_REPO_URL}`, `${ARCH_REPO_URL}` and `${APK_REPO_URL}` default to the
     production URLs and are overridden only by the tests.

5. **Install or upgrade** `agent-harbor` and `tmux`:
   - APT: `apt-get update`, then `apt-get install -y agent-harbor-archive-keyring agent-harbor tmux`.
   - DNF/YUM: `dnf install -y agent-harbor-archive-keyring agent-harbor tmux`, then
     `dnf upgrade -y agent-harbor`.
   - Pacman: `pacman -Syu --needed --noconfirm agent-harbor-keyring agent-harbor tmux`. This
     is a full upgrade, because Arch does not support partial upgrades.
   - APK: `apk update`, then `apk add --upgrade agent-harbor-keys agent-harbor tmux`.
   - (Approved 2026-12-11, ☐ not implemented: the keyring package names on the Pacman and APK
     lines.)

   The script names no other package and removes none. It names the keyring package so that the
   package is never autoremoved while the source names its file. A host with an `agent-harbor-fs` alone
   gets `agent-harbor` beside it, which depends on it. The retired `agent-harbor-cli` is not
   handled: a development machine that has it removes it by hand first
   ([Linux Package Repositories](#linux-package-repositories); approved 2026-12-11, replacing
   "the package manager's conflict applies").

   `agent-harbor` installs `ah`, `oq`, `ah-fs-snapshots-daemon`, the daemon's service (the
   socket-activated systemd units in the `.deb`, `.rpm` and Arch packages; the OpenRC service
   `/etc/init.d/ah-fs-snapshots-daemon` in the `.apk`), the approval polkit action and the desktop
   app, and pulls in `agent-harbor-fs` and `agent-harbor-ai-tools`.

6. **Verify.** The script runs `ah --version`, `oq --version` and `agentharborfs-fuse --help`,
   and checks that `/var/lib/agent-harbor/current/opt/agent-harbor/electron/agent-harbor-gui`
   exists (not on Alpine). On APT and DNF/YUM hosts it checks that `dpkg-query -S` or `rpm -qf`
   names `agent-harbor-archive-keyring` as the owner of the keyring file. It does not start the
   GUI. A failure exits 1.

7. **Print the completion message.** Step 1 follows the init system the family's package ships
   the snapshot daemon's service for: systemd for the `.deb`, `.rpm` and Arch packages, OpenRC
   for the `.apk`. On every family but Alpine:

   ```
   ╭─────────────────────────────────────────╮
   │  Agent Harbor installation complete! ✅  │
   ╰─────────────────────────────────────────╯

   Next steps:
     1. Let yourself use the snapshot daemon, and enable its socket:
        sudo gpasswd -a "$USER" agent-harbor
        sudo systemctl enable --now ah-fs-snapshots-daemon.socket

     2. Run onboarding wizard:
        ah onboard

     3. Launch TUI dashboard:
        ah tui

   For help: ah --help
   ```

   On Alpine, step 1 is the OpenRC one. It joins the group with busybox `addgroup`, because
   Alpine has no `gpasswd` unless `shadow` is installed:

   ```
     1. Let yourself use the snapshot daemon, and start it now and at boot:
        sudo addgroup "$USER" agent-harbor
        sudo rc-update add ah-fs-snapshots-daemon default
        sudo rc-service ah-fs-snapshots-daemon start
   ```

   The package's post-install hook prints the same step. Neither adds the service to a
   runlevel or starts it: as with the systemd socket, the group's members and the daemon's
   allowed datasets are the operator's decisions.

**Exit status:** `0` installed, upgraded, or left as it was on request; `1` failed or unsupported;
`2` a retired option, a `--variant` other than `agent-harbor`, or an unsupported `--version`.

#### macOS (DMG/App Bundle)

**Note:** macOS installation uses the app bundle approach. CLI binaries (`ah`, `ah-fs-snapshots-daemon`) are bundled inside the app at `/Applications/Agent Harbor.app/Contents/Resources/cli/`. No Nix installation required.

1. **Check prerequisites**
   - Verify Homebrew is installed (required for tmux)
   - If not: Print install instructions and exit

2. **Detect architecture**
   - `arm64` (Apple Silicon) is the only supported architecture
     ([PKG-REQ4](#pkg-req4-macos-releases-are-apple-silicon-only-and-every-channel-says-so-statusproposed)).
     On `x86_64` (Intel) the script stops and says Intel Macs are not supported
     instead of requesting a DMG that does not exist.

3. **Download Agent Harbor DMG**
   - URL: `https://downloads.agent-harbor.com/macos/latest/AgentHarbor-latest-arm64.dmg`
   - Or version-specific: `https://downloads.agent-harbor.com/macos/v{version}/AgentHarbor-{version}-arm64.dmg`
   - Save to temp directory

4. **Mount DMG**
   - Execute: `hdiutil attach /tmp/AgentHarbor.dmg -nobrowse -readonly`
   - Find mount point

5. **Install app bundle to /Applications**
   - Copy `Agent Harbor.app` from mounted DMG to a temporary sibling in
     `/Applications/`
   - Verify the copied bundle, then atomically rename it into place when the
     filesystem supports it
   - App bundle contains:
     - Electron GUI app
     - CLI binaries in `Contents/Resources/cli/`:
       - `ah`
       - `ah-fs-snapshots-daemon`
     - FSKit extension in `Contents/Extensions/`
   - Use `sudo` if `/Applications` not writable
   - Do not `rm -rf` an existing app bundle as the normal upgrade path while
     active Agent Harbor processes may still have files open. Move the old
     bundle aside for deferred cleanup, or leave it in place if the atomic
     replacement fails.

6. **Activate CLI and privileged helper payloads**
   - Stage user-level runtime files from the app bundle into
     `~/Library/Application Support/Agent Harbor/versions/{version}/`
   - Stage privileged helper files through `sudo ah-fs-snapshots-daemon install`
     into `/Library/Application Support/Agent Harbor/privileged/versions/{version}/`
   - Atomically update both current pointers

7. **Install daemon as LaunchDaemon** (using existing sudo)
   - Locate daemon installer from the active app bundle or user activation store
   - Execute: `sudo "$daemon_bin" install`
     - Daemon handles privileged payload activation and plist creation
     - Runs `launchctl bootstrap`
     - Waits for socket verification (30s timeout)
   - On success: Daemon installed and running
   - On failure: Print warning with manual install instructions

8. **Enable FSKit extension**
   - The FSKit extension lives in `Contents/Extensions/` and must be enabled
     for the user before it can mount filesystems.
   - Execute: `/Applications/Agent Harbor.app/Contents/Resources/cli/ah system enable-extensions`
     (it writes the per-user FSKit enabled-modules setting and checks the
     result with `pluginkit`; `crates/agentharborfs/src/modes/fskit_enablement.rs`).
   - Does not require `sudo` — the setting is user-scoped.
   - On success: Extension registered and active
   - On failure: Print warning with manual activation instructions
     (System Settings → General → Login Items & Extensions)

9. **Create CLI launcher**
   - Install or update a stable launcher at `/usr/local/bin/ah`:
     ```bash
     sudo install -m 0755 ah-launcher /usr/local/bin/ah
     ```
   - The launcher resolves the user activation store. It is not a symlink to
     the app bundle.

10. **Install tmux** (if needed)
    - Check if tmux is installed: `which tmux`
    - If not and Homebrew is available: `brew install tmux`
    - If Homebrew not available: Print install instructions

11. **Unmount DMG**
    - Execute: `hdiutil detach {mount_point} -quiet`

12. **Prompt to launch GUI app**

    ```
    ╭──────────────────────────────────────────╮
    │  Agent Harbor installation complete! ✅   │
    ╰──────────────────────────────────────────╯

    Agent Harbor has been installed to:
      /Applications/Agent Harbor.app

    The daemon has been installed and is running.
    CLI is available at: /usr/local/bin/ah

    Launch Agent Harbor now? [Y/n]:
    ```

    **User input handling:**
    - Default choice: **Yes** (pressing Enter launches app)
    - Accepted inputs for "Yes": `Y`, `y`, `yes`, `YES`, `<Enter>`
    - Accepted inputs for "No": `N`, `n`, `no`, `NO`
    - Invalid input: Re-prompt

13a. **If user chooses Yes:** - Execute: `open -a "Agent Harbor"` - Print: "Opening Agent Harbor..." - GUI app launches - GUI wizard runs remaining onboarding steps: - Daemon installation step is skipped (already installed) - FSKit extension activation step is skipped (already enabled by install script) - Agent setup (credential import, selection) - Completion

13b. **If user chooses No:** - Print next steps:

```text
You can launch Agent Harbor anytime from:
• Applications folder (Finder)
• Spotlight (⌘+Space, type "Agent Harbor")
• Command line: open -a "Agent Harbor"

      Or run CLI onboarding wizard:
        ah onboard

      Then launch TUI dashboard:
        ah tui

      For help: ah --help
```

**Exit status:**

- `0` - Installation succeeded
- `1` - Installation failed

### Windows Install Script

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-21 (IS-M11: W1 to W11, WQ1 (A), WQ2, WQ4,
WQ6 to WQ10 as drafted; WQ5 changed to "support arm64"; signing: "have
everything else prepared with the gap clearly acknowledged").

> **Gap: no release is installable through this script yet.** No signing
> certificate exists (2026-11-21). The script installs only an MSI whose
> Authenticode signature is valid, timestamped and Agent Harbor's (step 6),
> and a release publishes MSIs on channel 3 only when they are signed
> ([Code Signing](#code-signing)). Until the signing secrets exist and a
> release is signed, `windows/latest/SHA256SUMS` does not exist and the script
> stops at step 3, and `/windows` is not deployed (see Hosting below). The
> publisher's identity EKU (step 6) is recorded from that first signed release;
> while it is unset the script refuses every MSI.

`install/install.ps1` installs Agent Harbor's MSI for the current user. It runs
as `irm https://install.agent-harbor.com/windows | iex` and needs no
administrator rights, except for the one UAC prompt of the WinFsp prerequisite
(step 5). Options are given through a script block:

```powershell
irm https://install.agent-harbor.com/windows | iex                                                  # the latest release
& ([scriptblock]::Create((irm https://install.agent-harbor.com/windows))) -Yes                     # no prompts (automation)
& ([scriptblock]::Create((irm https://install.agent-harbor.com/windows))) -DryRun                  # print the commands, change nothing
& ([scriptblock]::Create((irm https://install.agent-harbor.com/windows))) -Version 0.7.0           # a given release
powershell -NoProfile -ExecutionPolicy Bypass -File install.ps1 -Yes                                # a downloaded copy
```

| Option                | Environment variable      | Meaning                                                                                                                                     |
| --------------------- | ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `-Version <v>`        | `AH_INSTALL_VERSION`      | `latest` (default) or a release version such as `0.7.0` or `v0.7.0`. Anything else exits 2 before any command runs, and is not echoed back. |
| `-Yes` (`-NoConfirm`) | `AH_INSTALL_YES=true`     | Answer every prompt yes: the upgrade, and the WinFsp install.                                                                               |
| `-DryRun`             | `AH_INSTALL_DRY_RUN=true` | Print every command that would change the system, in order, and change nothing. Read-only requests (the `SHA256SUMS` of step 3) still run.  |
| `-Verbose`            |                           | Debug output (PowerShell's common parameter).                                                                                               |
| `-Help`               |                           | Print the usage and exit 0.                                                                                                                 |

Any other argument exits 2 with the usage and `Nothing was installed.` The
POSIX options with no meaning on Windows (`--variant`, `--native`, `--auto` and
the retired ones) are unknown arguments here. `NO_COLOR=true` disables colour.

**How it runs.** Everything runs inside one function, so the script changes
nothing in the caller's session: no `$ErrorActionPreference`, strict mode,
TLS setting or variable outlives it. Under `iex` the script never calls
`exit`, which would close the user's window: it sets `$global:LASTEXITCODE` to
its exit status and returns. Run as a file (`-File`, `$PSCommandPath` set), it
exits with that status. Its source is ASCII, so Windows PowerShell 5.1 reads it
the same whatever the response's decoding.

1. **Check PowerShell.**
   - Windows PowerShell 5.1 (Desktop) and PowerShell 7.2 or later (Core) are
     supported. Anything older, or PowerShell on another operating system,
     stops with exit status 1.
   - Execution policy does not apply under `irm | iex`, because no script file is
     run. A downloaded copy run with `-File` is subject to it; the usage
     says to run it with `-ExecutionPolicy Bypass` for that process only. The
     script never changes the execution policy.
   - A session in Constrained Language Mode (AppLocker or WDAC) stops with exit
     status 1, saying the language mode and that the MSI can be installed
     directly by an administrator. The script needs .NET calls that mode
     forbids.
   - Run as `SYSTEM` (`S-1-5-18`), as in an Intune or other MDM push, the script
     stops with exit status 1. It installs for the calling user, so managed
     deployments install the MSI themselves ([Distribution Formats](#distribution-formats)).
   - On 5.1 it adds TLS 1.2 to `[Net.ServicePointManager]::SecurityProtocol`
     for its own requests (OR-ed with the current value, so TLS 1.3 stays
     available where the system has it), and restores the caller's value when
     it ends. If the first `irm` itself fails with "Could not create SSL/TLS
     secure channel", the documentation gives the one-line fix to run first.

2. **Detect the host.**
   - Windows build, from `CurrentBuildNumber` under
     `HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion`, and the product
     type: client 19045 or later, server 20348 or later. Anything older stops
     with exit status 1, naming the build found and the minimum.
   - Native architecture, from `PROCESSOR_ARCHITECTURE` under
     `HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`, not
     the process's own. An x64 PowerShell under emulation on an arm64 machine
     is arm64. `AMD64` installs the x64 MSI. `ARM64` is supported (operator
     decision of 2026-11-21, WQ5): it installs the arm64 MSI as soon as
     `SHA256SUMS` names one, which a release does once a real arm64 build is
     published ([Code Signing](#code-signing), the arm64 release dependency).
     Until then, when `SHA256SUMS` has no arm64 line, it stops with exit
     status 1: "Agent Harbor for Windows on Arm (arm64) is not released yet: no
     arm64 build is published yet. Nothing was installed." It never falls back
     to the x64 MSI, because the sandbox injects its DLL into native arm64
     processes. Anything else (`x86`) stops with exit status 1.

3. **Resolve the release.** Fetch
   `https://downloads.agent-harbor.com/windows/latest/SHA256SUMS`, or
   `windows/v<version>/SHA256SUMS` with `-Version`. The file has the format
   of GNU `sha256sum` (`<64 hex digits>  <file name>`), one line per file. The
   line for `AgentHarbor-<ver>-<arch>.msi` gives the version and the expected
   hash. A missing file (404), a missing line, a malformed line or a version
   that fails the format check stops with exit status 1 before any change.
   The version is never read from anywhere else, so the hash and the file are
   always of the same release.

4. **Check for an existing installation**, from the uninstall entries under
   `HKCU:` and `HKLM:` `\Software\Microsoft\Windows\CurrentVersion\Uninstall\`
   (both registry views) whose `DisplayName` is `Agent Harbor`.
   - Not installed: continue.
   - Installed for this user by the MSI, at the target version: print
     "Agent Harbor <version> is installed and is the latest version. Nothing
     was changed." (with `-Version`: "is the requested version") and exit 0.
   - Installed by the MSI at an older version: ask "Agent Harbor <version> is
     installed. Upgrade? [y/N]". `-Yes` answers yes. With no terminal and no
     `-Yes`, it changes nothing and exits 0, saying to run with `-Yes`.
   - Installed at a newer version than the target: stop with exit status 1,
     "Agent Harbor <installed> is installed, which is newer than <target>.
     Uninstall it first to install an older version. Nothing was installed."
   - Installed per machine (the MSI installed for all users, or the NSIS
     installer that releases before the MSI-only decision also built): stop
     with exit status 1, saying how it was installed and that it must be
     uninstalled from Settings, Apps first. A per-user MSI beside it would be
     a second installation with its own activation store. No NSIS
     installation is known to exist (every NSIS asset ever published has 0
     downloads, and none was published on channel 3), but the script still
     recognises one by its uninstall entry, whose `DisplayName` carries the
     version ("Agent Harbor 0.6.17") and which is not a Windows Installer
     product. An MSI cannot upgrade it: the two share no upgrade mechanism.

5. **WinFsp.** WinFsp is a hard runtime dependency
   ([WinFsp Dependency Handling](#winfsp-dependency-handling)) and a
   kernel-mode driver, so it is installed per machine. When
   `HKLM\SOFTWARE\WinFsp\InstallDir` is absent (64-bit and 32-bit views):
   - The script offers to install WinFsp `<pinned version>`, the version in
     `scripts/windows-devenv/toolchain-versions.env` (`DIY_WINFSP_VERSION`,
     2.1.25156 today), from its upstream release
     `https://github.com/winfsp/winfsp/releases`. The confirmation shows the
     command. Yes is the default with a terminal; with no terminal and no
     `-Yes`, it is skipped.
   - The download is checked like the MSI (step 6): a SHA-256 pinned in the
     script, and a valid, timestamped Authenticode signature whose subject `O=`
     is WinFsp's publisher (`NAVIMATICS LLC`), pinned in the script too. A
     download that fails either check stops with exit status 1, as in step 6.
     So does a download that cannot be fetched at all (GitHub unreachable, or
     an HTTP error, after the retries of step 3): nothing has been installed
     yet, and an Agent Harbor without its driver is not the installation the
     user asked for. The message names the URL and the reason, and
     <https://winfsp.dev/> for a manual install.
     <!-- R3 (a), Approved by Zahary Karadjov, 2026-11-23
     (bpp-is-m11-review-question.md): exit 1, over the draft's warn and
     continue. Declining, and a failed or declined elevated install, still
     warn and continue (below). The message's wording (it names the URL, the
     reason and https://winfsp.dev/) is amendment AM3, approved by
     Zahary Karadjov on 2026-11-25 (bpp-answers-2026-11-25.md). -->
   - It runs `msiexec /i <winfsp.msi> /qn /norestart /l*v <log>` through
     `Start-Process -Verb RunAs -Wait`, which is the one UAC prompt. If the
     prompt is declined or the install fails, the script warns and continues.
     The completion message then says that AgentHarborFS and sandbox sessions
     need WinFsp, with the URL.
   - Declining continues with the same warning. The MSI's own check does not
     block either.

6. **Download and verify the MSI.** Download
   `https://downloads.agent-harbor.com/windows/v<ver>/AgentHarbor-<ver>-<arch>.msi`
   into a new directory under `%TEMP%` that no other user can read: its ACL,
   not inherited, grants only this user, `SYSTEM` and the Administrators
   group, as a user profile's own does, because the Windows Installer service
   runs as `SYSTEM` and reads the package from there. Before
   that, check for 2 GB free on that drive and on the drive of
   `%LOCALAPPDATA%`. Then:
   <!-- R5, Approved by Zahary Karadjov, 2026-11-23: SYSTEM and Administrators
   in the ACL (an owner-only ACL would likely make msiexec fail with 2203). -->
   - **SHA-256.** `Get-FileHash -Algorithm SHA256` must equal the line from
     step 3. A mismatch stops with exit status 1: "The download does not match
     its published checksum. Nothing was installed." The file is deleted.
   - **Authenticode.** `Get-AuthenticodeSignature` must report `Status` `Valid`
     (the chain reaches a trusted root and the file is unchanged since it was
     signed). The signer certificate's subject `O=` must be Agent Harbor's
     publisher, `Schelling Point Labs Inc` (operator decision of 2026-11-21,
     WQ4), and its enhanced key usages must include the durable identity
     EKU of Agent Harbor's Azure Artifact Signing account. Both are constants
     in the script; the EKU is recorded from the first signed release, and
     while it is unset every MSI is refused. The subject and the thumbprint are not pinned, because
     Artifact Signing certificates last a few days. The signature must carry a
     timestamp (`TimeStamperCertificate` set). Without a timestamp it stops
     being valid when the short-lived certificate expires. `NotSigned`,
     `HashMismatch`, `NotTrusted`, any other status, another publisher or
     a missing timestamp stops with exit status 1: "The download is not signed
     by <publisher> (<status>). Nothing was installed." The file is deleted.
   - The checksum proves the file is the one the release published. The
     signature proves who built it. Both come before any `msiexec`. No option
     and no environment variable skips either.
   - Downloads use `Invoke-WebRequest -UseBasicParsing`, with the progress bar
     off (on 5.1 it slows a 400 MB download several times over), and are retried
     twice on a network error, never on a 404.

7. **Install or upgrade.** `msiexec /i "<msi>" /qn /norestart /l*v "<log>"`,
   run with `Start-Process -Wait -PassThru`. The MSI is per user, so there is
   no elevation. Its major upgrade replaces an older version in place, and the
   activation of the new payload is the application's, not the script's
   ([Windows MSI](#canonical-locations) row). Exit codes from `msiexec`:
   `0` succeeded; `3010` succeeded, and the completion message adds that a
   restart is needed; `1602` cancelled, exit 1; `1618` another installation is
   running, exit 1 with "try again when it finishes"; anything else, exit 1
   with the code and the log's path.

8. **Verify.** From the `InstallLocation` of the new uninstall entry, run
   `resources\cli\ah.exe --version` and `resources\cli\oq.exe --version`. The
   first must print the installed version. A failure exits 1, keeping the log.

9. **Print the completion message** (box characters only when the console's
   output encoding is UTF-8, otherwise `+`, `-` and `|`):

   ```
   ╭─────────────────────────────────────────╮
   │  Agent Harbor installation complete! ✅  │
   ╰─────────────────────────────────────────╯

   Next steps:
     1. Run onboarding wizard:
        ah onboard

     2. Launch TUI dashboard:
        ah tui

   For help: ah --help
   To uninstall: Settings > Apps > Installed apps > Agent Harbor
   ```

   When `ah` does not resolve on `PATH` in a new session (the user `Path` in
   `HKCU\Environment` and the machine `Path`), each `ah` above is printed as the
   full path of the installed `ah.exe`, in quotes, preceded by `&`. Without
   WinFsp, a line before "Next steps" says:
   `WinFsp is not installed: AgentHarborFS and sandbox sessions need it. Install it from https://winfsp.dev/ .`
   The Agent Harbor app is in the Start menu. The script
   does not start it.

**Uninstall.** The script installs nothing that Windows' own uninstall does
not remove: Settings, Apps, Installed apps, Agent Harbor (or `msiexec /x
<ProductCode>`, which `-Help` prints). It never uninstalls anything itself.
WinFsp is a separate product and stays installed. What uninstall must remove
is specified in [Cleanup, Final Uninstall, and Forced Destructive
Uninstall](#cleanup-final-uninstall-and-forced-destructive-uninstall).

**Proxies.** The script uses the system proxy. On 5.1 it sets
`[Net.WebRequest]::DefaultWebProxy.Credentials` to the user's default network
credentials, so an authenticating corporate proxy works. When `HTTPS_PROXY` is
set it passes it as `-Proxy` (7 reads the variable itself; 5.1 does not).

**Logging.** Every run writes
`%LOCALAPPDATA%\Agent Harbor\install-logs\<UTC timestamp>.log`: the script's
messages and each command it ran with its exit status, followed by the
`msiexec` logs (`/l*v`) of WinFsp and Agent Harbor. A failure prints the log's
path. `-DryRun` writes no log. The downloaded MSI is deleted when the script
ends, whether it succeeded or not.

**Hosting.** `scripts/bundle-install-script.sh` writes `install.ps1` beside
the POSIX bundle and adds the rewrites `/windows /install.ps1 200` and
`/windows/ /install.ps1 200` to `_redirects`, so `irm` gets the script in one
response. Previews (`nix-ci.yml` `build-install-script`) always carry it.
Production (`release.yml` `generate-install-script`) carries it only once
`windows/latest/SHA256SUMS` exists on channel 3 and the script's identity EKU
is set; until then it bundles `--without-windows`, because `/windows` would
only answer with the script's own refusal.

<!-- R4, Approved by Zahary Karadjov, 2026-11-23: this Hosting paragraph. -->

**Exit status:** `0` installed, upgraded, already current, or left as it was
on request (including `-DryRun`); `1` failed, unsupported, or refused
verification; `2` an unknown argument or an invalid `-Version`.

---

### GUI Integration After Install Script

When the GUI app is launched (either by install script or manually):

1. **Detect install script completion:**

- Check if daemon is running: `GET /api/onboard/daemon-status`
- If `installed && running`: Daemon was installed by install script

2. **Adapt wizard flow:**

- **Skip daemon installation step**
- Show notification: "✓ Daemon configured during installation"
- **Skip FSKit extension activation step** (macOS only)
- Show notification: "✓ FSKit extension enabled during installation"
- Proceed to agent setup

This prevents redundant daemon installation and FSKit activation prompts for install script users.

### Error Handling

**Critical errors** (stop installation):

- An unsupported host, a retired option or an unsupported `--version`: stop before any change
- The repository key or package index cannot be fetched, or the repository is unsigned
- The package manager fails to install or upgrade the packages
- An installed command fails verification
- Cannot create /Applications directory (macOS)
- Windows: a download whose SHA-256 differs from `SHA256SUMS`, or whose Authenticode signature is not valid, timestamped and Agent Harbor's
- Windows: the WinFsp download cannot be fetched, or fails its SHA-256 or signature check (exit status 1 before anything is installed)
- Windows: Constrained Language Mode, `SYSTEM`, a per-machine or newer installation, `msiexec` failing

**Non-critical errors** (warn and continue):

- Daemon installation fails → User can install manually later
- tmux installation fails → User can install manually
- GUI launch fails → Print manual launch instructions
- Windows: WinFsp declined, its UAC prompt declined, or its `msiexec` fails → warned, with the URL, in the completion message

**Idempotency:**

- Detect existing installations, and offer the upgrade before changing them
- Skip steps that are already complete
- Safe to re-run after partial installation

### Testing

**Automated tests:**

- `ci.yml` `verify-install-script` (`scripts/verify-install-script-e2e.sh`): the bundled script, piped
  into `sh` as users run it, installs from test repositories built from the run's packages, in
  the production layout, on Ubuntu, Debian, Fedora, Rocky Linux, Arch and Alpine. `ah --version`,
  `oq --version` and `ah --help` then work. The APT and YUM test repositories are signed with a
  throwaway key the bundle pins, and the run checks the keyring package
  ([The release key and its keyring package](#the-release-key-and-its-keyring-package), Checks);
  the Arch and Alpine ones are unsigned. `just test-install-script-signed-repos` runs the APT and
  DNF/YUM part on packages with stand-in payloads.
- `install-script-distro-test.yml` (`tests/install-script-distro-test/`): a branch's bundle against the
  production repositories, on each listed distribution, with the expected outcome per distribution.
  It installs the full `agent-harbor` with its desktop dependencies, so it runs nightly (on `dev`)
  and in every release dry run (release.yml calls it), and not on every pull request (operator
  decision H2 (a), Zahary Karadjov, 2026-11-25).
  When production serves no keyring yet, the dry run reports the seven APT and DNF/YUM installs as
  NOT TESTED, never as passed, and the check after publishing demands them.
- Unit tests of the bundle, with fake package managers (`just test-install-script-posix-entry`,
  `-one-dispatcher`, `-distro-detection`, `-repo-lines`, `-prerequisites`, `-rerun`, `-dry-run`,
  `-verify`, `-nix-route`): the POSIX entry under dash, busybox `sh` and bash, the route and the exact
  commands for each host, and the refusals.
- `tests/install-script-intel-macos-test`: an Intel Mac is refused before any download; Apple Silicon
  requests the arm64 DMG.
- `just test-install-script-windows-unit` (`tests/install-script-windows/*.Tests.ps1`): Pester, run
  with `pwsh` on Linux. It covers argument parsing and exit codes, the `-Version` check, host
  detection, `SHA256SUMS` parsing, checksum and signature decisions against fixtures, the
  existing-installation decisions and the prompt, the WinFsp decision, `-DryRun`'s command list and
  `msiexec` exit codes. Windows-only commands are mocked.
- `ci.yml` `verify-install-script-windows` (`tests/install-script-windows-e2e/`): the script, under
  Windows PowerShell 5.1 and PowerShell 7, installs, upgrades and refuses fixture MSIs signed in the
  job, from a local server, on a self-hosted Windows runner. _Not yet written_ (IS-M11 schedules it).
- `just test-install-script-windows-served`: `/windows` and `/install.ps1` of a deployment serve the
  bundled `install.ps1` as `text/plain; charset=utf-8`, and `/` serves the POSIX bundle.

**Manual tests:**

- Fresh macOS VM: Run install script → Verify GUI launches → Complete wizard
- Fresh Linux VM: Run install script → Run `ah onboard` → Launch `ah tui`
- Re-run install script: Verify idempotency, no duplicate installations

---

## Windows Packaging

### Design Constraints

Windows packaging is governed by a few platform realities:

1. **End users expect a single installer** — not a tarball or a pile of
   files. One MSI per architecture serves every route through its properties:
   the install script and manual installs, per user or per machine, and IT
   deployment (Group Policy, Intune or SCCM, `msiexec /qn`). No NSIS installer
   is built.
   <!-- MSI1 (b), Approved by Zahary Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md, Part 6): "MSI only ... Drop NSIS: target,
   installer.nsh, recipes, toolset and tests ... The MSI stays dual-purpose." -->
2. **WinFsp is a hard runtime dependency** for the AgentHarborFS Windows adapter
   and for the sandbox's hidden fallback mounts. See
   [Local-Sandboxing-on-Windows §3](Sandboxing/Local-Sandboxing-on-Windows.md)
   and [AgentHarborFS-WinFsp-Adapter](AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md).
3. **Authenticode signing is required** to avoid SmartScreen warnings.
   Two modes are supported: a self-signed certificate for local development
   and Azure Artifact Signing (managed HSM certs) for production CI.
4. **The Windows sandbox needs an interpose DLL** in addition to executables;
   `ah_sandbox_interpose_shim.dll` is bundled alongside the `.exe`s.
5. **No daemon binary on Windows.** `ah-fs-snapshots-daemon` is Unix-only.
   Sandbox privilege boundaries on Windows are provided by AppContainer + Job
   Objects (per Local-Sandboxing-on-Windows §15), with a small WFP/loopback
   helper added as a follow-up if required. The installer therefore does
   **not** ship a Windows analogue of `ah-fs-snapshots-daemon`.

### Installer Payload

The MSI produces this package-source layout in its installation directory
(`%LOCALAPPDATA%\Programs\Agent Harbor\` per user, `%ProgramFiles%\Agent
Harbor\` per machine, unless another is chosen), with the Electron app's
auxiliary files in `resources/` next to the main `.exe`:

```text
<install dir>/
  Agent Harbor.exe                    # Electron host
  ah.exe                              # Stable CLI launcher
  resources/
    ah-lib/                           # Standard library (review agents, skills, …)
    cli/
      ah.exe                          # CLI with embedded webui + voice features
      llm-api-proxy.exe               # LLM API proxy
      agentharborfs-winfsp-host.exe         # AgentHarborFS WinFsp adapter host
      ah_sandbox_interpose_shim.dll   # Sandbox interpose DLL (cdylib)
      oq.exe                          # Org query/schema CLI (named in AH_OQ_BIN by ah.exe)
      ah-mcp-connector.exe            # Built-in SaaS connector server (started only from beside ah.exe)
    voice-models/                     # Bundled voice runtime — see §Voice
      whisper/
        ggml-base.bin                 # Offline Whisper STT model (~141 MB)
      piper/
        runtime/windows-x86_64/       # piper.exe + onnxruntime.dll + espeak-ng
        voices/                       # en_US-lessac-medium.onnx + .onnx.json
    app.asar
    …
```

The files in `resources/cli/` are not the long-lived runner execution location.
On first launch and after installer-driven upgrades, the app activates them into
the Windows activation store:

```text
%ProgramData%\Agent Harbor\versions\<version>\ # per-machine install
  resources\
    ah-lib\
    cli\
      ah.exe
      llm-api-proxy.exe
      agentharborfs-winfsp-host.exe
      ah_sandbox_interpose_shim.dll
      oq.exe
      ah-mcp-connector.exe
    voice-models\
      whisper\
      piper\
%ProgramData%\Agent Harbor\current.json
```

For per-user installs, the same layout lives under
`%LOCALAPPDATA%\Agent Harbor\versions\<version>\`. The stable launcher reads
`current.json` and starts the selected version. Daemons and `ah agent record`
runners must be started from the activated payload, not from installer-owned
`resources/cli`, so MSI upgrades can replace the application without
touching files that active runners have open.

The set of files in `resources/cli/` and `resources/voice-models/` is locked in
by integration tests
(`crates/ah-sandbox-windows-e2e-tests/tests/windows_packaging_contract_tests.rs`)
which fail CI if any required entry is removed from the
`win.extraResources` block of `electron-builder.yml`, from the
`build-cli-windows-x64` Justfile recipe, or from the `windows-package`
provisioning profile.

The Windows hot-upgrade guarantee starts only after this activation-store
launcher is in use. Upgrading from older packages that launched runners
directly from `resources/cli/ah.exe` may still require a drain-or-restart
migration because those files are controlled by the installer.

### WinFsp Dependency Handling

WinFsp is **not** bundled in the installer (it is a kernel-mode driver with
its own signed installer maintained upstream at <https://winfsp.dev/>).

The MSI detects WinFsp at install time. electron-builder's `msi` target
compiles a fixed WiX template with no option for a custom `.wxs`, so the
WinFsp check is injected into the generated `project.wxs` by the top-level
`msiProjectCreated` hook `build-resources/msiProject.cjs` (named `msiWinFsp.cjs` before BPP-M2u). The hook adds a WiX
`<RegistrySearch>` for `HKLM\SOFTWARE\WinFsp\InstallDir` (64-bit and 32-bit
views) plus a non-fatal JScript custom action that warns the user — with the
<https://winfsp.dev/> URL — when WinFsp is absent. The warning runs only under
an attended install (`UILevel >= 4`) and uses `Return="ignore"` so it never
aborts the install ("warn, don't hard-block", so the GUI can still guide the
user through a manual WinFsp installation); silent MDM/Intune deployments
(`/qn`) skip the dialog so the push never hangs, and the
[Windows Install Script](#windows-install-script) offers to install WinFsp
itself (step 5).

The check is locked in by the packaging contract test
(`windows_packaging_contract_tests.rs`).

### Voice (Windows)

The Windows package ships a working voice subsystem — both cloud and offline
speech-to-text and offline text-to-speech — with no extra setup for the end
user. See [Voice Backend System](Voice-Backend-System.md) and
[Voice Local Backends](../docs/archive/milestone-status/Voice-Local-Backends.md) for the subsystem
design.

**`ah.exe` is built with voice features compiled in.** The
`build-cli-windows-x64` Justfile recipe builds `ah-cli` with `--features
ah-cli/voice`. The `voice` feature of `ah-cli` re-exposes three `ah-voice`
Cargo features:

| `ah-voice` feature | Capability                              | Native dependency                                                                  |
| ------------------ | --------------------------------------- | ---------------------------------------------------------------------------------- |
| `local-whisper`    | Offline STT (whisper.cpp)               | whisper.cpp built from source (CMake + libclang) — statically linked into `ah.exe` |
| `cloud-whisper`    | Cloud STT via an HTTP transcription API | `reqwest` (no native lib)                                                          |
| `neural-vad-onnx`  | ONNX neural voice-activity detection    | `ort` (ONNX Runtime crate)                                                         |

The Sherpa-ONNX backends (streaming ASR, Kokoro / Kitten TTS) are **not**
included: per [Voice Backend System](Voice-Backend-System.md) they are opt-in
"higher-quality local candidates", and `sherpa-onnx-sys`'s build script
downloads unpinned native archives, which is unacceptable for a reproducible
release build. The always-compiled `threshold-vad` backend provides VAD; the
`neural-vad-onnx` feature links `ort` for forward compatibility.

**The installer bundles the offline voice runtime** under
`resources/voice-models/`:

- **Whisper GGML model** — `ggml-base.bin` (~141 MB). The `base` tier is
  bundled rather than `tiny` (~74 MB) or `small` (~466 MB): it is the
  size/accuracy sweet spot for command dictation, and ~141 MB is modest next
  to the Electron runtime. Offline STT works with no model download.
- **Piper TTS runtime** — `piper.exe` plus its own ONNX Runtime
  (`onnxruntime.dll`), espeak-ng / phonemize DLLs, and `espeak-ng-data`. Piper
  is an external executable (not a Cargo feature). Because the Piper zip ships
  its own ONNX Runtime, **no separate ONNX Runtime DLL is bundled**.
- **Piper voice model** — `en_US-lessac-medium.onnx` plus its `.onnx.json`
  config.

These assets are downloaded and checksum-verified by
`scripts/provision-voice-local-models.py` (the `windows-package` profile) into
`resources/voice-models/` — a gitignored directory — before electron-builder
packages it. `build-electron-windows-x64` depends on the
`provision-voice-models-windows` recipe so the assets are always present at
package time.

**Runtime discovery.** `crates/ah-voice/src/bundled.rs` resolves the bundled
assets relative to the executable: `ah.exe` is installed at
`resources/cli/ah.exe`, so the voice runtime sits at `../voice-models` —
`resources/voice-models/`. `model_manager::model_cache_dir()` returns the
bundled `whisper/` directory when it exists (otherwise the per-user cache),
and the Piper backend falls back to the bundled `piper.exe` / voice model.
`default_local_model()` selects whichever Whisper model the package bundled.
The `AH_VOICE_MODELS_DIR` environment variable overrides the location. This
makes voice work for a fresh install, not just a developer checkout.

The bundled voice resources are locked in by the packaging contract test
(`windows_packaging_contract_tests.rs`).

### Code Signing

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-25 (decision MSI4 (a) of
`bpp-msi-only-question.md`, recorded in `bpp-answers-2026-11-25.md` Part 4;
it holds for whichever Windows formats are built, and Part 6 later chose the
MSI only).

**Every Windows binary is signed inside electron-builder, before it is
packed.** `electron-builder.yml` wires the hook as `win.signtoolOptions.sign`
(`./build-resources/customSign.cjs`), and electron-builder calls it for each
file at the point where that file is final: every `.exe`, `.dll` and `.node`
it copies into the package (extra resources are signed as they are copied;
`win.signExts` adds `.dll` and `.node`, which it otherwise leaves unsigned),
the app executable after its resources are edited, and then the MSI. So the
MSI carries signed binaries, and any update metadata computed from it hashes
the signed installer. Nothing signs after electron-builder: a signature added
to a binary after its installer was packed never reaches a user, and a
re-signed installer no longer matches the metadata hashed from it.

| Mode    | Trigger                                     | Signer (`scripts/sign-windows-local.sh --sign-file`)                 |
| ------- | ------------------------------------------- | -------------------------------------------------------------------- |
| Prod CI | `AZURE_CODE_SIGNING_ENDPOINT` + Azure creds | signtool.exe + Azure Artifact Signing dlib                           |
| Local   | `WIN_CSC_LINK` / `WIN_CSC_KEY_PASSWORD` set | the self-signed certificate from `just user-setup`                   |
| None    | neither set                                 | files stay unsigned; refused when `AH_WINDOWS_SIGNING_REQUIRED=true` |

The hook decides and the script signs, so CI, local builds and tests share
one signer. The credentials reach the script through the environment only.
`win.signtoolOptions.signingHashAlgorithms` is `[sha256]`: electron-builder
calls the hook once per digest, and its default would sign each executable
twice and the MSI with SHA-1, so the hook refuses any other digest.
`win.signtoolOptions.publisherName` is `Schelling Point Labs Inc`, the subject
an updater checks a downloaded installer against; electron-builder cannot
read it from a certificate it never sees when signing goes through Azure. The
hook is CommonJS, hence the `.cjs` extension: `electron-app/package.json`
declares `type: module`.

`scripts/sign-windows-local.sh` without `--sign-file` runs the local pipeline:

1. Build the MSI via `just build-electron-windows-x64`, which signs
   it, and every binary inside them, as above.
2. Verify Authenticode signatures with `Get-AuthenticodeSignature` for every
   `.exe`, `.msi`, `.dll` and `.node` under the release directory.

The release checks what users get, not only the outer files:

- `scripts/check-windows-update-metadata.py` runs after every Windows build
  and fails the job when any update metadata beside the installers
  (`SHA256SUMS`, `latest.yml`, a `.blockmap`) does not describe their bytes
  on disk. A build that writes no metadata has nothing to check.
- With `-Contents`, `scripts/verify-windows-installer-signatures.ps1` expands
  each MSI with an administrative install (`msiexec /a`) and requires every
  PE file it installs to be `Valid` and timestamped. Every run that signed runs
  it, dry runs included.

Tests: `tests/windows_signing_contract_test.py`,
`tests/custom_sign_hook_test.cjs`, `tests/check_windows_update_metadata_test.py`
and the Pester cases in `tests/install-script-windows/VerifyInstallerSignatures.Tests.ps1`
(`just test-windows-signing`, `just test-install-script-windows-unit`).
Signing itself is proved only on a Windows runner, by the release job's
checks above.

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-21 (IS-M11, W10, amended by the
operator's signing answer).

A release publishes Windows installers on channel 3 only when they are signed.
**Gap:** no signing certificate exists yet (2026-11-21), so no release is
signed and none is installable through the [Windows Install
Script](#windows-install-script); adding the secrets is
`docs/contributors/how-to-add-windows-signing-secrets.md`. The requirement
switches on with the secrets: the first step of each Windows release job
(`scripts/windows-signing-gate.sh`) decides.

- A release tag with the six signing secrets (`AZURE_CODE_SIGNING_ENDPOINT`,
  `AZURE_CODE_SIGNING_NAME`, `AZURE_CERT_PROFILE_NAME`, `AZURE_TENANT_ID`,
  `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`) must sign: after signing,
  `Get-AuthenticodeSignature` must report `Valid` with a timestamp for every
  published `.msi`, and for every PE file each one installs
  (`scripts/verify-windows-installer-signatures.ps1 -Contents`), or the job
  fails.
- A release tag with only some of them fails at once, instead of skipping
  signing.
  <!-- R1, Approved by Zahary Karadjov, 2026-11-23. -->
- A release tag with none builds unsigned installers, with a warning, and does
  not publish them on channel 3. This is the state until the certificate
  exists.
  <!-- R2, Approved by Zahary Karadjov, 2026-11-23: warn and publish nothing,
  instead of W10's "fails when the endpoint is unset", per the operator's
  "have everything else prepared". -->
- Dry runs and other dispatches sign exactly when `AZURE_CODE_SIGNING_ENDPOINT`
  is set, as before.

`SHA256SUMS` is computed from the signed files, in the publish job
(`scripts/upload-windows-cloudflare.sh`), never from build output, after the
job checks each file's signature again
(`scripts/verify-windows-msi-authenticode.sh`: `osslsigncode verify` against
the root of Azure Artifact Signing's certificates and timestamps,
`scripts/windows-signing/microsoft-identity-verification-root-2020.pem`, then
the signer's `O=` and a verified timestamp). The script uploads the versioned MSIs,
then `windows/v<ver>/SHA256SUMS`, then `windows/latest/SHA256SUMS` last. It
writes `windows/latest/SHA256SUMS` only when the version that file names on
channel 3 is absent or older. Equal is allowed only with identical bytes, and a
newer one is left in place. A versioned file that exists with other bytes fails
the job. `republish_tag` runs the same script on the tag's MSIs from its GitHub
release, after `osslsigncode verify` confirms their signature, `O=` and
timestamp, so republishing an older release never moves `latest` backwards. A
release whose MSI carries no signature at all (every release before the
certificate exists) is not republished: the job warns and uploads nothing, as
the publish job does for an unsigned release.

<!-- Amended 2026-11-26 (BPP-M2u implementation): what republish_tag does with
a release that was never signed, which the rule left open; failing would fail
every republish of the repositories until a certificate exists. The
publish job's osslsigncode re-check against Microsoft Identity Verification
Root 2020, and not republishing a release that was never signed (the job warns
and uploads nothing): Approved by Zahary Karadjov, 2026-11-27
(bpp-answers-2026-11-27-amendments.md). -->

**What a dry run may write.** `_staging/` is on the public downloads host, so a
dry run writes nothing outside its own run unless it is dispatched with
`stage_windows_feed`, which is off by default. The jobs of `release.yml` that
publish packages, the install script or a release run only for a `v*` tag, or
for `republish_tag`, which publishes an existing release's files again. Verified
by `tests/release_publishing_scope_contract.py`.

A dry run signs like a release and checks the signatures in the same job, then
deletes the signed files. Its artifacts hold their checksums and the results
(`macos-signing-record`, `windows-<arch>-signing-record`) for one day, and
unsigned or ad hoc signed macOS and Windows files for three days; these hold
only built files, checksums and results. The fleet name gate fails
when a job succeeded and its artifact is gone, except for those signed files.

**The macOS signing window.** The Developer ID key is on the runner only while
the app and the DMG are signed: it is prepared after the build and removed
before any other step runs, also when signing fails. No package manager, `just`
recipe or `nix develop` runs in between, and the job checks before and after
that no key file exists. The notarization key exists only inside the
notarization step, which a dry run skips. Verified by
`tests/macos_signing_window_contract.py`.

Only a release tag's build is configured with the production update feed; dry
runs and every other build use `_staging/<run id>/windows/`, to which a dry run
dispatched with `stage_windows_feed` uploads and which the channel probe then
checks (`--prefix`) ([Windows Updates](#windows-updates)). Uploads under
`_staging/` expire after 14 days by an R2 lifecycle rule set in `infra` (UPD7
(a), Zahary Karadjov, 2026-11-25; ☐ pending). These rules are BPP-M2u's,
approved 2026-11-25 (UPD3),
not implemented yet. The publish job uploads only the x64 MSI. **arm64 release dependency:** the arm64 MSI is
published only from a real arm64 build. Each Windows recipe builds the
installers of one architecture, the one whose CLI it built: `win.target` in
`electron-builder.yml` names no `arch`, so the recipe's `--x64` or `--arm64`
decides. Until 2026-11-21 it listed both, which made the x64 job build an
arm64 MSI carrying x64 CLI binaries
(`issues/2026-11-12-the-windows-x64-release-job-also-builds-and-publishes-arm64-installers-whose-cli-binaries-are-x64.org`).
`build-windows-arm64` has not completed on the Windows-ARM runner pool,
whose guest sizing is an open infrastructure change. Once it does, the
publish job passes `--include-arm64` and the install script installs it.

### Distribution Formats

<!-- provenance: developer -->

| Format | Use Case                                                                                  | Built By                                                                |
| ------ | ----------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| MSI    | Every Windows install: install script, manual, IT (Group Policy, Intune, SCCM, `msiexec`) | `just build-electron-windows-x64` / `just build-electron-windows-arm64` |

The MSI is the only Windows installer.

<!-- MSI1 (b), Approved by Zahary Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md, Part 6): "MSI only ... Drop NSIS: target, installer.nsh,
recipes, toolset and tests ... The MSI stays dual-purpose. Fix the per-machine
Path component." -->

It is per architecture (`Agent Harbor <ver>.msi` for x64, `Agent Harbor <ver>
arm64.msi` for arm64; channel 3 names them `AgentHarbor-<ver>-<arch>.msi`) and
installs the one Agent Harbor package: the Electron app with the CLI core in
`resources\cli\` (`ah.exe`, `oq.exe`, `ah-background.exe`, …). There is no
CLI-only Windows installer (PKG-REQ10).

It is electron-builder's assisted MSI (`oneClick: false`, not `perMachine`),
a dual-purpose package (`ALLUSERS=2`, `MSIINSTALLPERUSER=1`;
<https://learn.microsoft.com/en-us/windows/win32/msi/single-package-authoring>):

| Choice                                                                               | Attended                                           | Unattended                                                    |
| ------------------------------------------------------------------------------------ | -------------------------------------------------- | ------------------------------------------------------------- |
| Per user (default, no administrator rights), `%LOCALAPPDATA%\Programs\Agent Harbor\` | "Just for you" in the scope dialog                 | `msiexec /i <msi> /qn`                                        |
| Per machine, `%ProgramFiles%\Agent Harbor\`, with elevation                          | "Everyone", which then offers the directory dialog | `msiexec /i <msi> /qn ALLUSERS=1` (or `MSIINSTALLPERUSER=""`) |
| Installation directory                                                               | The directory dialog (per-machine branch)          | `APPLICATIONFOLDER=<dir>`, in either scope                    |

An installation keeps its scope for repairs, upgrades and removal. A per-user
and a per-machine installation on one machine are two installations, each
with its own activation store ([Canonical Locations](#canonical-locations));
the install script refuses to add the first beside the second (step 4).

The MSI appends that `resources\cli\` directory to the `Path` of its install
scope, so `ah` runs in a new terminal, and its uninstall removes the entry:
the user's (`HKCU\Environment`) for a per-user install, the machine's for a
per-machine one. The `msiProjectCreated` hook `build-resources/msiProject.cjs`
adds two components of the product feature to the generated WiX project, each
with an `<Environment>` element (`Part="last"`, `Permanent="no"`): one with
`System="no"` and an `HKCU` key path, one with `System="yes"` and an `HKLM`
key path. Each carries a `<Condition>` on the resolved scope
(`ALLUSERS = 1 OR (ALLUSERS = 2 AND NOT (MSIINSTALLPERUSER = 1))` is per
machine), so exactly one of them is installed. Until 2026-11-25 there was
only the first, so a per-machine install wrote the installing user's `Path`.
`tests/msi_user_path_hook_test.py` evaluates both conditions for every way
the scope is set. Not yet confirmed on Windows: that WiX compiles the
conditioned components and that a per-machine install's new terminal finds
`ah` for another user.

<!-- WQ8, Approved by Zahary Karadjov, 2026-11-21: "the MSI doesn't put ah on
PATH. Fix that in the MSI"; until it is on PATH, the install script's
completion message prints the full path. The text that writes WQ8 down is
amendment AM4, approved by Zahary Karadjov on 2026-11-25
(bpp-answers-2026-11-25.md). The per-machine half: MSI1 (b), Approved by
Zahary Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md, Part 6), "Fix the
per-machine Path component". -->

**Earlier releases** (up to 0.6.17) also built a per-machine NSIS installer
(`Agent Harbor Setup <ver>.exe`). None was published on channel 3, and every
published NSIS and MSI asset has 0 downloads, so no migration is run. The
install script still detects an NSIS installation and refuses to install
beside it (step 4). How it differed from the MSI is recorded in
`issues/2026-11-25-the-nsis-installer-force-kills-every-process-running-from-the-install-directory-on-upgrade-and-uninstall.org`.

**Updates.** electron-updater cannot update an MSI
(<https://www.electron.build/docs/targets>: MSI "Not supported via
electron-updater"), so Windows does not use electron-builder's updater, and
the top-level `publish:` block does not serve Windows. The installed app
updates itself through Agent Harbor's own updater
([Windows Updates](#windows-updates)). A Windows installation can also be
upgraded by running the [Windows Install Script](#windows-install-script)
again or by installing the newer MSI; each is the MSI's major upgrade, and
each is refused by the package, killing nothing, while Agent Harbor runs.
Until the package guard is implemented (BPP-M2u), a silent MSI shuts running
sessions down through Restart Manager
(`issues/2026-11-25-a-silent-msi-install-or-upgrade-shuts-down-running-agent-harbor-sessions-through-restart-manager.org`).

### Windows Updates

<!-- provenance: developer -->

<!-- UPD3, Approved by Zahary Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md
Part 8, on bpp-windows-updater-question.md §5): the updater design UPD1 (a),
our own; the package guard UPD2 (b), on install, upgrade and repair but not on
uninstall; built on MSI1 (b) (MSI only, with our own updater), MSI2 (a) (check
and notify, install only on request, DISABLE_AUTOUPDATER=1 turns it off), MSI5
(a), and static hosting on channel 3 (Part 3). The uninstall paragraph below
is the adjustment UPD2 (b) requires. GS1 (a), approved by Zahary Karadjov,
2026-11-27: the guard runs after RemoveExistingProducts (below); and the
uninstall's exit code corrected to the measured behaviour, approved the same
day. -->

☐ Approved, not implemented ([BPP-M2u](../milestones/2026-11-02-Background-Process-Packaging.milestones.org)).

The installed app updates itself from channel 3 through `ah-update-helper.exe`
(`crates/ah-windows-updater`) and the app's update UI
(`electron-app/src/main/windows-updater.ts`). No update server, no
electron-updater and no third-party updater are involved.

**Source.** `windows/latest/SHA256SUMS` on channel 3, the file the
[Windows Install Script](#windows-install-script) reads, parsed by the same
rules (step 3). The update is the one `AgentHarbor-<ver>-<arch>.msi` line of the
machine's native architecture, and only when `<ver>` is greater than the
installed version (first three numbers, as the script compares). An older or
equal version is never offered. The feed is fixed when the app is built:
`https://downloads.agent-harbor.com/windows` for a release tag,
`https://downloads.agent-harbor.com/_staging/<run id>/windows` for every other
CI build, and `https://downloads.agent-harbor.com/_staging/local/windows` for a
build outside CI (`scripts/windows-update-feed.sh`, which the release jobs run
with the signing gate's `AH_RELEASE_TAG_RUN`).

<!-- Amended 2026-11-26 (BPP-M2u implementation): a build outside CI has no
run id; it gets the fixed `_staging/local/` feed the design (question file
§3.10) named but this paragraph left out. Approved by Zahary Karadjov, 2026-11-27
(bpp-answers-2026-11-27-amendments.md). -->

**Checking and installing.** In the packaged app installed by this MSI, unless
`DISABLE_AUTOUPDATER` is `1` or `true` in the process, user or machine
environment (read at each check; then no request is made), the app checks at
start and every 6 hours with one HTTPS request and, when a newer version
exists, notifies the user. It downloads and installs only when the user asks.
A per-machine installation installs with the elevation Windows Installer
requests (UAC); a per-user one needs none.

**Verification.** Exactly as the install script's step 6: the SHA-256 from
`SHA256SUMS`, and an Authenticode signature that is `Valid`, timestamped and
Agent Harbor's (`O=Schelling Point Labs Inc` and the identity EKU). In addition,
the package's UpgradeCode must be Agent Harbor's and its `ProductVersion` the
version its name gives. The file is held open against writing from the
verification until `msiexec` exits, in a directory under
`%LOCALAPPDATA%\Agent Harbor\updates\` whose ACL grants only the user,
`SYSTEM` and Administrators. No option or environment variable skips a check.

**Applying an update never force-closes anything**
([Packaged Component Upgrade Stance](#packaged-component-upgrade-stance)).
While the daemon reports live sessions (the test of PKG-REQ8 item 13), the
update waits as pending and nothing is closed. Otherwise the app asks the
Background Process and, while runners still run from the installation
directory, an idle daemon to quit, and quits itself; the helper, running from
its own copy outside the installation directory, runs `msiexec` only when no
process runs from the installation directory, and otherwise kills nothing and
restarts the app. It runs `msiexec` in the installation's own scope and
directory (`ALLUSERS=1 /passive` per machine, `MSIINSTALLPERUSER=1 /qn` per
user, `APPLICATIONFOLDER` always) and never runs elevated itself. It then
starts the new version, which activates its payload as on first launch and,
once the activation store exists, requests the daemon hot-upgrade.

**The package refuses installs, upgrades and repairs on every route.** The MSI
sets `MSIRESTARTMANAGERCONTROL=Disable`, so Windows Installer never shuts an
application down, and its custom action `AhRefuseWhileRunning` fails an
install, upgrade or repair, killing nothing, while any process runs from the
installation directory. This holds for manual installs, the install script,
Intune and SCCM, and winget alike. The directories it watches are
`APPLICATIONFOLDER` and the recorded location of the product being upgraded or
removed: the MSI records its directory as the product's `InstallLocation`
(`ARPINSTALLLOCATION`), and an immediate custom action of the same DLL,
`AhGuardPrepare`, collects them and the mode before the install script runs, so
the deferred guard, which runs as LocalSystem and sees every session's
processes, receives them as its `CustomActionData`. Both are in
`ah_msi_guard.dll`, built from `crates/ah-windows-updater/msi-guard` (package
`ah-msi-guard`; a Cargo package has one library, so the DLL is a nested
package of the updater's crate) and carried in the MSI's Binary table, not
installed.

<!-- Amended 2026-11-26 (BPP-M2u implementation): electron-builder's template
records no InstallLocation, on which the updater's "the installation the
running app belongs to" and the guard's "the installed product's directory"
both depend; a deferred action reads only CustomActionData, so the
directories are collected by an immediate action; and the DLL's package.
Kept in this spec: Approved by Zahary Karadjov, 2026-11-27
(bpp-answers-2026-11-27-amendments.md). -->

The guard runs right after `RemoveExistingProducts`, which the MSI schedules
`afterInstallInitialize`, so the old product is removed inside the same
transaction. On an upgrade, the installed product's own guard runs first, in
refuse mode, inside its removal (`UPGRADINGPRODUCTCODE` is set), before any
of its files is touched, and a refusal rolls the whole upgrade back; the new
package's guard then covers a fresh install and a repair, before
`InstallFiles`. **The one gap:** an upgrade from a build made before the
guard existed (every release before BPP-M2u) may close running Agent Harbor
processes, because the product being removed has no guard and no
`MSIRESTARTMANAGERCONTROL=Disable`. Pre-guard builds were never published on
the public channel and have no updater, so only a manual install or the
install script over such a build meets it.

<!-- GS1 (a), approved by Zahary Karadjov, 2026-11-27
(bpp-answers-2026-11-27-gs1.md): the guard runs after RemoveExistingProducts,
with the gap above. Amended 2026-11-27 (BPP-M2u, windows_msi_update_e2e on
win-ci-bare-001): the approved design placed the guard before
RemoveExistingProducts. Windows Installer refuses that package: a deferred
custom action between InstallInitialize and a RemoveExistingProducts
scheduled afterInstallInitialize is error 2613, and every install of such an
MSI fails with 1603
(https://learn.microsoft.com/windows/win32/msi/removeexistingproducts-action).
The guard now follows RemoveExistingProducts; with that change all 13 cases
of the end-to-end test pass. -->

**Uninstall proceeds while Agent Harbor runs, kills nothing, and says so**
(UPD2 (b)). A final uninstall (`REMOVE=ALL` without `UPGRADINGPRODUCTCODE`;
the old product's removal inside an upgrade is covered by the refusal above)
is not refused. With Restart Manager disabled, it stops no process, and what
it does to live sessions is this:

- Every Agent Harbor process keeps running: the GUI, the Background Process,
  the daemon, and each session's runner and agent.
- Files that a running process has loaded (its `.exe`, `.dll` and `.node`
  images) are in use; Windows Installer moves them aside and removes them at
  the next restart, and the uninstall exits `0`. It exits `3010` (restart
  required) only when a file cannot be moved. The install script accepts both
  codes.
  <!-- Amended 2026-11-27, approved by Zahary Karadjov, 2026-11-27 ("correct
  to measured"): the UPD3 text said the uninstall exits 3010 whenever a
  loaded file is in use. Measured by windows_msi_update_e2e on
  win-ci-bare-001: Windows Installer moves a loaded image to
  C:\Config.Msi\*.rbf, schedules its deletion at restart and exits 0; 3010
  was seen only when a file could not be moved. -->
- Files no process has open are removed at once. Before the Windows activation
  store exists ([Installed-Version-Activation](../milestones/Installed-Version-Activation.milestones.org)
  M5), runners run from the installation directory, so a live session that
  later starts another Agent Harbor program from it (`llm-api-proxy.exe`,
  `agentharborfs-winfsp-host.exe`, the sandbox shim, a new `ah.exe`) fails at
  that step. Once runners run from the activation store, the uninstall does not
  touch the files of live sessions, and the activation store keeps each
  referenced version as [Cleanup, Final Uninstall, and Forced Destructive
  Uninstall](#cleanup-final-uninstall-and-forced-destructive-uninstall)
  requires.
- `ah` leaves `Path`, and the Start Menu entry and the uninstall entry go, so
  nothing new starts from the removed installation.

It is never silent about it. In the same position as the refusal,
`AhRefuseWhileRunning` runs in warning mode on a final uninstall: it lists the
processes that run from the installation directory in the Windows Installer
log, and in an uninstall with a user interface it shows "Agent Harbor is
running (<names>). If you continue, its sessions keep running until they end
or Windows restarts, Agent Harbor files they have not loaded yet are removed
now, and the rest are removed at the next restart. Cancel, then quit Agent
Harbor and finish or stop its sessions, to uninstall cleanly." with OK (which
continues) and Cancel; Cancel ends the uninstall with nothing removed (`1602`).

<!-- Amended 2026-11-26 (BPP-M2u implementation): "Continue and Cancel" became
"OK and Cancel": a custom action's message box is Windows Installer's
(MsiProcessMessage, INSTALLMESSAGE_USER), whose button sets are the
MessageBox ones it supports, and OK/Cancel is the one that fits
(https://learn.microsoft.com/en-us/windows/win32/api/msiquery/nf-msiquery-msiprocessmessage).
OK (which continues) and Cancel: Approved by Zahary Karadjov, 2026-11-27
(bpp-answers-2026-11-27-amendments.md). --> A silent

uninstall (`/qn`) logs the same text and continues. Stopping the processes is
left to the user, or to a forced destructive uninstall, which this MSI does
not perform.

**Gap: no signing certificate yet** (2026-11-25). Nothing is published under
`windows/` until a release is signed ([Code Signing](#code-signing)), and the
helper, like the install script, refuses every file while the identity EKU is
unrecorded. The end-to-end test signs with the development certificate and
verifies against it; nothing is skipped.

**Accepted window: no atomic idle stop** (UPD6 (a), Zahary Karadjov,
2026-11-25). A session the daemon accepts between the GUI's session check and
the idle daemon's stop is cut off; the helper's re-check and the package guard
see runner processes, not a session whose runner has not started. The window is
accepted until the daemon offers an atomic "stop if idle"
(`issues/2026-11-25-the-per-user-daemon-has-no-atomic-stop-if-idle-so-a-session-started-between-the-check-and-the-stop-is-cut-off.org`,
owned by the Daemon Hot Upgrades plan); the updater then uses it.

**Staging uploads expire** (UPD7 (a), Zahary Karadjov, 2026-11-25). The R2
bucket gets a 14-day expiry rule on `_staging/`, set in `infra`; ☐ the infra
change is pending.

Verified by `tests/windows-msi-update-e2e/`, `windows_update_verdict_parity`,
`tests/windows_update_publish_test` and `tests/windows_update_contract_test.py`.

<!-- Approved by Zahary Karadjov, 2026-11-29 (bpp-answers-2026-11-29-uac-5.md),
as written. He asked for the automation (bpp-answers-2026-11-29-uac.md) and
approved its design and limits (bpp-answers-2026-11-29-uac-3.md) and the
interim key input (bpp-answers-2026-11-29-uac-4.md) the same day. -->

**The UAC prompt of a per-machine update** (✓ approved by Zahary Karadjov,
2026-11-29). `windows_uac_update` (`tests/windows-uac-update/`) checks it once
per release candidate, on a disposable Windows 11 VM restored from a warm
snapshot through gosti's libvirt backend, with UAC as Windows ships it
(`EnableLUA` 1, `ConsentPromptBehaviorAdmin` 5, `ConsentPromptBehaviorUser`
3, `PromptOnSecureDesktop` 1). It runs once per account: an administrator in
Admin Approval Mode (`uac-admin`, asked Yes or No) and a standard user
(`uac-user`, asked for an administrator's credentials, which the host types
for the administrator the prompt preselects). The logged-on account installs
N per machine, starts the app and runs the update through the helper as the
app does; the host reads the prompt from the VM's screen by OCR and answers
it with the VM's keyboard. It requires, for both accounts:

- the prompt is on the secure desktop and shows "Verified publisher:" with
  the simple name `Get-AuthenticodeSignature` gives for the MSI's signer;
  the program it names is a Windows Installer package (Windows names the
  package by its installer-cache copy, `<hex>.msi`, not by the product);
- declining leaves N installed per machine in the same directory and running
  again, and `last-result.json` records msiexec's exit code **1602**
  (the user cancelled), measured for both accounts on Windows 11 23H2
  on 2026-11-29; 1625 never occurred, and the helper still treats it the
  same;
- accepting installs N+1 into the same directory, which then runs.

It does not prove: what a person sees and does (the prompt is read by OCR
and answered by virtual hardware input); other UAC policies; or the
production publisher name, unless the run uses a signed release candidate
(the test certificate shows `Agent Harbor E2E Test`). Two things Windows does
that the test meets: a prompt requested by a process that is not in the
foreground is held back as a flashing UAC button on the taskbar until it is
activated (the test activates it from the keyboard), and an unanswered
prompt is cancelled after about two minutes, with msiexec exiting 1602. The
manual steps of BPP-M2u row (k) remain the fallback when the VM pool is
unavailable.

### Key Source Files

| File                                                                                 | Purpose                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `electron-app/electron-builder.yml` (`win:`/`msi:`)                                  | Windows packaging config — the MSI target, extraResources                                                                                                                                                                                                                                                                                    |
| `electron-app/build-resources/msiProject.cjs` (named `msiWinFsp.cjs` before BPP-M2u) | MSI `msiProjectCreated` hook — injects the WinFsp check and the per-user and per-machine `Path` entries into the WiX project, `MSIRESTARTMANAGERCONTROL=Disable`, `MajorUpgrade Schedule="afterInstallInitialize"`, `ARPINSTALLLOCATION`, and the `AhRefuseWhileRunning` guard from `AH_MSI_GUARD_DLL` ([Windows Updates](#windows-updates)) |
| `crates/ah-windows-updater` (BPP-M2u, planned)                                       | `ah-update-helper.exe` (`check`, `stage`, `apply`) and `ah_msi_guard.dll`, the package guard's custom action ([Windows Updates](#windows-updates))                                                                                                                                                                                           |
| `electron-app/src/main/windows-updater.ts` (BPP-M2u, planned)                        | The update notification, the live-session deferral, closing the GUI and the Background Process ([Windows Updates](#windows-updates))                                                                                                                                                                                                         |
| `electron-app/build-resources/customSign.cjs`                                        | electron-builder's signing hook (`win.signtoolOptions.sign`): signs every binary before it is packed, then the MSI                                                                                                                                                                                                                           |
| `scripts/sign-windows-local.sh`                                                      | The signer the hook runs (`--sign-file`: Azure or the dev certificate), and the local build + verify pipeline                                                                                                                                                                                                                                |
| `scripts/check-windows-update-metadata.py`                                           | Fails the job when `SHA256SUMS`, `latest.yml` or a `.blockmap` does not describe the installer bytes                                                                                                                                                                                                                                         |
| `scripts/verify-windows-installer-signatures.ps1`                                    | Release check: MSIs Valid and timestamped, and with `-Contents` every PE file they install                                                                                                                                                                                                                                                   |
| `crates/ah-sandbox-windows-e2e-tests/tests/windows_packaging_contract_tests.rs`      | Locked-in spec contract — installer payload, MSI-only target, MSI prerequisite check and `Path`, voice assets, sign hook, publish                                                                                                                                                                                                            |
| `Justfile` `build-cli-windows-x64`                                                   | Builds `ah.exe` with `--features ah-cli/voice`, `llm-api-proxy.exe`, `agentharborfs-winfsp-host.exe`, and `ah_sandbox_interpose_shim.dll`                                                                                                                                                                                                    |
| `scripts/build-oq-from-cargo-lock.py`                                                | Builds `oq.exe` at the `org-query` revision `Cargo.lock` pins (`cargo install --locked`), beside `ah.exe`                                                                                                                                                                                                                                    |
| `Justfile` `provision-voice-models-windows`                                          | Downloads and checksum-verifies the bundled voice runtime into `resources/voice-models/`                                                                                                                                                                                                                                                     |
| `scripts/provision-voice-local-models.py` (`windows-package` profile)                | Pinned URLs/checksums for the bundled Whisper model and Piper runtime/voice                                                                                                                                                                                                                                                                  |
| `crates/ah-voice/src/bundled.rs`                                                     | Resolves bundled voice assets relative to `ah.exe` at runtime                                                                                                                                                                                                                                                                                |
| `docs/contributors/getting-started-on-windows.md`                                    | Dev environment bootstrap, including WinFsp install                                                                                                                                                                                                                                                                                          |
| `docs/contributors/how-to-set-up-production-code-signing.md`                         | Azure Artifact Signing setup                                                                                                                                                                                                                                                                                                                 |

---

## Code Signing and Notarization

### Signing Order

All macOS signing follows Apple's inside-out requirement
([TN2206](https://developer.apple.com/library/archive/technotes/tn2206/_index.html)):
sign nested bundles and executables first, then the containing bundle. Do **not** use
`--deep`.

1. Sign CLI binaries in `Resources/cli/` (hardened runtime)
2. Sign `AgentHarborFSKitExtension.appex` with FSKit entitlements
3. Sign `Library/LoginItems/Agent Harbor Background Process.app` with its own
   entitlements
4. Sign `AgentHarbor.app` with host app entitlements
5. Sign the DMG itself

### Local Development

- **Certificate**: Apple Development (per-developer, in Keychain)
- **Setup**: `just user-setup` auto-detects the certificate and sets `CODESIGN_IDENTITY`
- **Signing tool**: `codesign` (Apple's native tool, requires GUI session context)
- **Notarization**: `just notarize-local` using `rcodesign` with App Store Connect API key
- Credentials: `NOTARY_API_KEY` (base64 .p8), `NOTARY_API_KEY_ID`, `NOTARY_API_ISSUER_ID`
- Pipeline: build → sign → DMG → `rcodesign notary-submit --staple` → verify

### CI (Production)

- **Certificate**: Developer ID Application (from GitHub Secrets, PEM format)
- **Signing tool**: `rcodesign` (Rust tool — avoids Keychain/GUI session issues on
  headless nix-darwin CI runners where Apple's `codesign` fails with "no identity found")
- **Notarization**: `xcrun notarytool submit --wait` (Apple's tool, uses App Store
  Connect API key from Secrets)
- **Stapling**: `xcrun stapler staple` embeds the notarization ticket for offline
  Gatekeeper verification
- **`--for-notarization` flag**: Tells rcodesign to add hardened runtime + timestamp
  (equivalent to `codesign --options runtime --timestamp`)
- **One re-sign of the whole app**: a single `rcodesign sign` re-signs the app and
  every nested bundle inside out. rcodesign does not carry a nested bundle's
  existing entitlements over, so each nested bundle with entitlements of its own is
  given them by a scoped `--entitlements-xml-file <bundle-relative path>:<file>`:
  the FSKit extension, the Background Process bundle, the bundled Claude Code, and
  the four Electron helpers (`Contents/Frameworks/Agent Harbor Helper{, (GPU),
(Plugin), (Renderer)}.app`), which get `entitlements.mac.inherit.plist`
  (`allow-jit` and `allow-unsigned-executable-memory`, nothing else): without
  them their V8 cannot start under the hardened runtime.
  `tests/macos_release_helper_entitlements_contract_test.py` checks the helpers.
- **Background Process check**: after that re-sign, and again on the signed DMG,
  `scripts/check-macos-background-process.py` fails the workflow unless
  `Contents/Library/LoginItems/Agent Harbor Background Process.app` exists, its
  `Info.plist` has bundle id `com.agentharbor.AgentHarbor.BackgroundProcess` and
  executable `ah-background`, `Contents/MacOS/ah-background` is executable and
  links only system libraries (`/usr/lib/`, `/System/`) with no `LC_RPATH` into
  `/nix/store`, its signature grants `com.apple.security.device.audio-input`, and
  `codesign --verify --deep --strict` passes on the bundle and on the app. Each step
  before it degrades silently when the bundle is missing, so this check is what
  makes such a build fail.
- **`ah-background` is built on its own**: the `build-cli-darwin-*` recipes build it
  in a separate `cargo build`, because Cargo unifies features across the packages
  of one build and `ah-cli` would otherwise link ONNX Runtime into it; staging
  (`fix-macos-nix-refs.sh`) deletes the `/nix/store` `LC_RPATH` the dev shell bakes
  into every binary from binaries that load nothing through `@rpath`.

**Note:** There is a plan to unify local and CI pipelines so both use `rcodesign` for
signing and `rcodesign notary-submit --staple` for notarization. See
`docs/Release-Checklist.md` for the TODO.

### Entitlements

The Electron host app and the FSKit extension each have their own entitlements file.
The host app entitlements include Electron-specific exceptions for the V8 JavaScript engine.

The host app claims no restricted entitlement (any `com.apple.developer.*` key,
`keychain-access-groups` or `com.apple.application-identifier`). macOS
refuses to launch a Developer ID program that claims one unless a provisioning
profile embedded in its bundle authorizes it, and notarization, `spctl` and
`codesign --verify` all accept such an app, so the failure would first show on a
user's Mac. The host needs neither FSKit's entitlement nor
`system-extension.install`: `fskit.fsmodule` belongs to the extension, and the
extension is an ExtensionKit app extension in `Contents/Extensions/`, enabled by
the user, never installed through `OSSystemExtensionRequest`. The release check
`tests/macos_release_entitlements_contract_test.py` fails when `build-macos`
names, for any program but the extension, an entitlements file that claims a
restricted entitlement while the job embeds no profile for it. It reads only the
files the sign step names, so a nested program signed without a scoped file is
not covered.

**Host app** (`electron-app/build-resources/entitlements.mac.plist`):

| Entitlement                                              | Purpose                                                               |
| -------------------------------------------------------- | --------------------------------------------------------------------- |
| `com.apple.security.cs.allow-jit`                        | JIT compilation for Chromium's V8 engine (Electron requirement)       |
| `com.apple.security.cs.allow-unsigned-executable-memory` | V8 requires loading unsigned executable memory (Electron requirement) |
| `com.apple.security.application-groups`                  | IPC with extension via `group.com.agentharbor.AgentHarbor`            |

**FSKit extension** (`adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements`):

| Entitlement                                         | Purpose                                                   |
| --------------------------------------------------- | --------------------------------------------------------- |
| `com.apple.security.app-sandbox`                    | Required for FSKit modules                                |
| `com.apple.developer.fskit.fsmodule`                | Core FSKit filesystem module capability                   |
| `com.apple.security.files.user-selected.read-write` | User file access                                          |
| `com.apple.security.application-groups`             | IPC with host app via `group.com.agentharbor.AgentHarbor` |

**Background Process** (`crates/ah-background/macos/entitlements.plist`):

| Entitlement                             | Purpose                                                                         |
| --------------------------------------- | ------------------------------------------------------------------------------- |
| `com.apple.security.device.audio-input` | Hold-to-talk records in process; the hardened runtime denies the mic without it |

**Bundled Claude Code** (`electron-app/build-resources/entitlements.mac.claude-code.plist`,
scoped to `Contents/Resources/cli/claude-code-acp-runtime/claude`; see "Bundled
AI agents" under [macOS App Bundle Structure](#macos-app-bundle-structure)).
Signing the app replaces Anthropic's signature on that executable, so it gets
the set Anthropic signs it with (read from the darwin-arm64 Claude Code
2.1.322's code signature):

| Entitlement                                              | Purpose                                                   |
| -------------------------------------------------------- | --------------------------------------------------------- |
| `com.apple.security.cs.allow-jit`                        | JavaScriptCore's JIT (Claude Code is a Bun executable)    |
| `com.apple.security.cs.allow-unsigned-executable-memory` | JavaScriptCore's executable memory                        |
| `com.apple.security.cs.disable-library-validation`       | Loading native modules that our team did not sign         |
| `com.apple.security.device.audio-input`                  | Claude Code's voice input; the hardened runtime denies it |
| `com.apple.security.automation.apple-events`             | Claude Code's AppleScript automation                      |

<!-- K1-A2 (the "Bundled Claude Code" entitlements file and table):
Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2). -->

**ah-node** (`electron-app/build-resources/entitlements.mac.ah-node.plist`, signing
identifier `com.agentharbor.AgentHarbor.ah-node`; [Agent-Harbor-Electron.md § The ah-node gate](Agent-Harbor-Electron.md#the-ah-node-gate)). It gets only what V8
needs:

| Entitlement                                              | Purpose                |
| -------------------------------------------------------- | ---------------------- |
| `com.apple.security.cs.allow-jit`                        | V8's JIT               |
| `com.apple.security.cs.allow-unsigned-executable-memory` | V8's executable memory |

It carries none of the host app's other entitlements: no
`keychain-access-groups`, no `application-groups`, no FSKit or
system-extension entitlement and no provisioning profile. Library validation
stays on, so it loads only the team-signed framework.

The extension's `fskit.fsmodule` entitlement is restricted: the extension's
Developer ID provisioning profile must authorize it, and it may require approval
from Apple (FSKit is new as of macOS 15.4). See M9 in [../milestones/Packaging.plan.org](../milestones/Packaging.plan.org) for the approval
process.

**Electron build signing architecture (inside-out, per Apple TN2206):**

electron-builder uses `entitlementsInherit` (set to a separate
`entitlements.mac.inherit.plist` with only JIT + unsigned-executable-memory) for
Electron helper processes (Renderer, GPU, Plugin) when it signs. The release
does not sign with electron-builder: its single rcodesign re-sign gives the
helpers that file itself (see "One re-sign of the whole app"). The FSKit extension requires
different entitlements (`app-sandbox` + `fskit.fsmodule`) that are incompatible with
the helper entitlements — so it must be signed separately.

This is handled by:

1. **`afterPack.cjs`** hook — runs after the `.app` is assembled but _before_
   electron-builder invokes `@electron/osx-sign`. Signs the extension with its
   FSKit-specific entitlements and embeds provisioning profiles for both the host app
   and the extension.

2. **`signIgnore`** in `electron-builder.yml` — regexes that tell `@electron/osx-sign`
   to skip `AgentHarborFSKitExtension.appex` and `Agent Harbor Background Process.app`
   entirely, preserving the signatures `afterPack.cjs` applied with their own
   entitlements.

3. electron-builder then signs the host app and all helpers with the host entitlements
   and `entitlementsInherit` respectively, sealing the already-signed extension inside.

This satisfies Apple's inside-out signing requirement: the innermost bundle (extension)
is signed first, then the outer bundle (host app) is signed on top.

### Provisioning Profiles

Production (Developer ID) builds require provisioning profiles embedded at:

- Host app: `Contents/embedded.provisionprofile`
- Extension: `Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/embedded.provisionprofile`

These profiles link the code signing identity to the entitlements approved by Apple.
Development builds (with SIP disabled) do not require provisioning profiles.

Reference: [Apple TN3125: Inside Code Signing — Provisioning Profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)

---

## Binary Portability Requirements

Every binary shipped to end users must be self-contained — it must not reference paths
that only exist in the build environment (e.g., `/nix/store`). This is a hard requirement
because users install Agent Harbor on standard Linux distributions and macOS machines that
do not have Nix.

### Linux

| Binary Type                          | Requirement                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Verification                                                                                                                                                |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Portable (patchelf'd)                | No `/nix/store` in `ldd` output; system linker; bundled `libseccomp.so.2`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `scripts/verify-portable-*.sh`                                                                                                                              |
| Musl static                          | `ldd` reports "statically linked" or "not a dynamic executable"                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `scripts/verify-portable-*.sh`                                                                                                                              |
| AI coding agents                     | Same as above — no `/nix/store` references                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `scripts/verify-portable-ai-tools.sh`                                                                                                                       |
| Background Process (`ah-background`) | GTK cannot be linked statically, so it ships its own glibc loader (`ld.so`) and its complete ELF closure, including the libraries loaded with `dlopen` (appindicator, xkbcommon, Wayland, X11, libglvnd, the Vulkan loader), with a bundled font, `fonts.conf` and XKB data, under `lib/ah-background/`. The launcher (`bin/ah-background` in the `ah-background-portable` Nix output, `resources/cli/ah-background` in the Electron packages) runs it through that loader with `FONTCONFIG_FILE` and `XKB_CONFIG_ROOT` set, so it needs neither the system linker nor a minimum host glibc. No `/nix/store` loader, RPATH or path `NEEDED` entry; every `NEEDED` library is bundled; every file matches `runtime.json` and is the build architecture. | `scripts/linux-background-package.py verify`, run when the Nix package is built, when `build-cli-linux-*` stages it and in electron-builder `afterPack.cjs` |

### macOS

| Binary / Component                | Requirement                                                                         | Verification |
| --------------------------------- | ----------------------------------------------------------------------------------- | ------------ |
| `ah` CLI                          | `otool -L` shows only system frameworks (`/usr/lib/`, `/System/`) — no `/nix/store` | Needed       |
| AI coding agents                  | Same — no `/nix/store` dylib references                                             | Needed       |
| `sandbox-tools`                   | All binaries self-contained — no `/nix/store` dylib references                      | Needed       |
| `AgentHarborFSKitExtension.appex` | Only system frameworks                                                              | Needed       |

**Why this matters on macOS:** Nix-built macOS binaries link against dylibs in
`/nix/store/<hash>-*`. When the app bundle is copied to another machine (which is the
entire point of DMG distribution), those paths don't exist. The binary will crash at
launch with `dyld: Library not loaded`.

**Detection method:** For each Mach-O binary in the bundle, run `otool -L` and assert
that no output line contains `/nix/store`. For fat (universal) binaries, check each
architecture slice. The check must cover:

- All executables in `Contents/MacOS/`
- All executables in `Contents/Resources/cli/`
- All executables in `Contents/Resources/sandbox-tools/` (once bundled)
- All binaries inside `Contents/Extensions/AgentHarborFSKitExtension.appex/`

---

## Installation Methods Summary

| Method                                              | Platform                                      | Target User                                                                                                                            | Req ID   |
| --------------------------------------------------- | --------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- | -------- |
| Website install script (`curl \| sh`)               | Linux                                         | Developers discovering via website                                                                                                     | REQ-IM1  |
| APT/YUM repositories                                | Linux                                         | Users wanting automatic updates                                                                                                        | REQ-IM2  |
| Direct .deb/.rpm/.pkg.tar.zst/.apk                  | Linux                                         | Offline installation, air-gapped systems                                                                                               | REQ-IM3  |
| AppImage (Electron desktop app)                     | Linux                                         | Users without root, portable installs                                                                                                  | REQ-IM4  |
| Portable or musl-static CLI tarball                 | Linux                                         | CLI without root or a package manager                                                                                                  | REQ-IM12 |
| Docker image (discontinued)                         | —                                             | None; see [§ Discontinued: the Docker image](#discontinued-the-docker-image)                                                           | REQ-IM5  |
| Server role images (hub, LLM proxy, inference node) | Linux (amd64, arm64; GPU variants amd64 only) | People who self-host a hub, an LLM proxy or an inference node; not for running agents; see [§ Server role images](#server-role-images) | REQ-IM14 |
| macOS .dmg                                          | macOS                                         | Typical macOS users (drag-and-drop)                                                                                                    | REQ-IM6  |
| Homebrew cask                                       | macOS                                         | Homebrew users (the DMG's app); the CLI-only formula is retired                                                                        | REQ-IM7  |
| NixOS module (agent-harbor/nixpkgs)                 | NixOS                                         | NixOS users                                                                                                                            | REQ-IM9  |
| Arch Linux package                                  | Linux                                         | Arch/Manjaro users                                                                                                                     | REQ-IM10 |
| Alpine APK package                                  | Linux                                         | Alpine users, container base images                                                                                                    | REQ-IM11 |
| Windows install script (`irm \| iex`)               | Windows                                       | Windows users                                                                                                                          | REQ-IM8  |
| Windows MSI installer                               | Windows                                       | IT-managed deployments, manual installs                                                                                                | REQ-IM13 |

The install script is published in two ways:

- **Production:** `.github/workflows/release.yml` job `generate-install-script` bundles the script and
  deploys it to `https://install.agent-harbor.com` with each release ([channel 9](#public-release-channels)).
  The same deployment serves `install/install.ps1` at `/windows` and `/install.ps1`.
- **Previews:** `.github/workflows/nix-ci.yml` job `build-install-script` deploys the script of each
  branch and pull request to `https://agent-harbor-install.pages.dev` and branch-specific preview
  subdomains.

A preview is the script under review, not the code under review: it installs the released packages
from the production repositories (on NixOS it prints the module configuration). Neither bundle carries
anything built at bundle time except its provenance (commit, pull request).

### Discontinued: the Docker image

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-21 (D1 to D4 of the G6 v3 draft, as
drafted). Narrowed by Zahary Karadjov, 2026-11-27 (bpp-answers-2026-11-25.md
Part 19): the discontinuation covers the image for running agents; server
roles have images of their own ([§ Server role images](#server-role-images)).
The narrowed text: Approved by Zahary Karadjov, 2026-11-28
(bpp-answers-2026-11-29-si.md).

`ghcr.io/agent-harbor/agent-harbor` is no longer built or published. Tags pushed
before the discontinuation (up to `0.6.16-amd64`) stay pullable and get no
updates. `:latest` is not moved again.

**Reason.** Agent Harbor manages agents on the user's computer. It launches
them, their tools, their sandbox and the snapshot daemon as processes on that
machine, against the user's checkouts. A process inside a container cannot do
any of that outside the container, so a container image cannot distribute
Agent Harbor for running agents. The one case where Agent Harbor runs agents
in a container is a devcontainer. There the agent is meant to run inside the
container, and the devcontainer base images serve it
([Nix-Devcontainer/Devcontainer-Design.md](Nix-Devcontainer/Devcontainer-Design.md)).
A server that runs no agent (the hub, the LLM proxy, the inference node) has
none of these needs, and is published as a server role image.

Users who want Agent Harbor in an image of their own install a Linux channel
from the table above into it: the portable tarball, or the native package in a
Debian, Fedora, Arch or Alpine base. Inside a container, Agent Harbor applies
the devcontainer provider rule
([CLI-FS-Snapshot-Provider-Selection.md § Inside a devcontainer](CLI-FS-Snapshot-Provider-Selection.md#inside-a-devcontainer))
when the container declares itself a devcontainer, and the host rules
otherwise.

The Helm chart under `deploy/helm/agent-harbor` uses this image. It is not
published and does not run. The server role images do not revive it.

### Server role images

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-28 (bpp-answers-2026-11-29-si.md, on
bpp-question-2026-11-27-docker-server-images.md). Plan: BPP-M6 in
[2026-11-02-Background-Process-Packaging.milestones.org](../milestones/2026-11-02-Background-Process-Packaging.milestones.org).

Each release publishes one container image per server role, as one family
built by one recipe. An image runs its role and nothing else: no agent,
executor or sandbox runs in it, and it is not a way to install Agent Harbor
([PKG-REQ10](#pkg-req10-agent-harbor-is-one-package-and-a-name-and-version-identify-one-file-statusapproved)).
The server role images are not a public release channel, and
[PKG-REQ1](#pkg-req1-every-public-channel-serves-the-latest-release-statusproposed)
does not count them. The roles are separate images rather than one image with
the role chosen at `docker run`, because the inference node's GPU stack shares
almost nothing with the hub and the proxy, while the hub and the proxy share
their common parts through identical layers (measurements:
bpp-question-2026-11-27-docker-server-images.md SI1).

| Image                                 | Role                                                           | Variants                     | Platforms                                   | Runs                                                                     | Contains                                                                                   |
| ------------------------------------- | -------------------------------------------------------------- | ---------------------------- | ------------------------------------------- | ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------ |
| `ghcr.io/agent-harbor/hub`            | Self-hosted hub ([Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)) | none                         | `linux/amd64`, `linux/arm64`                | `ah server start --no-access-point-loop`, state in `/var/lib/ah`         | `ah`, CA certificates, tzdata                                                              |
| `ghcr.io/agent-harbor/llm-proxy`      | Remote LLM proxy ([Remote-LLM-Proxy.md](Remote-LLM-Proxy.md))  | none                         | `linux/amd64`, `linux/arm64`                | `llm-api-proxy serve-remote`, state and store in `/var/lib/ah-llm-proxy` | `llm-api-proxy`, `ah` (for `ah credentials` on the proxy's store), CA certificates, tzdata |
| `ghcr.io/agent-harbor/inference-node` | Inference node ([Inference-Node.md](Inference-Node.md))        | `cpu`, `llm`, `voice`, `all` | `linux/amd64` (`cpu` may add `linux/arm64`) | `ah-inference-node`, state and models in `/var/lib/ah-inference`         | as its spec lists per variant; never models, never the GPU driver                          |

**Rules for every server role image.**

- **Build.** Each image is assembled by Nix `dockerTools.streamLayeredImage`
  from the derivations the release and the role's NixOS module use, in the
  release job that built them, without a Docker daemon. When reprobuild can
  produce OCI images and the catalog has the roles' packages, the images move
  to those recipes, which AgentHarborOS will also use. The switch keeps this
  section's contract and is made only after both builds pass the contract test.
- **Contents.** No shell and no package manager. A static binary is copied
  in as a file, without its store references. Each Agent Harbor binary the
  portable tarball also ships is byte-identical to the tarball's. An image
  that needs dynamic libraries (the inference node) ships a Nix closure of
  runtime outputs only: no compiler, binutils, headers or `-dev` outputs, and
  no CUDA compiler. CA certificates, tzdata and the image's user complete
  every image.
- **Layers.** Each part two images share (`ah`, `llm-api-proxy`, the base)
  is one layer with the same digest in each, so a host that runs several
  roles pulls each part once. Up to 120 layers; large libraries get layers of
  their own.
- **Architectures.** `linux/amd64` and `linux/arm64`, one index per tag,
  unless the table above declares fewer for an image or variant.
- **Reproducible.** The same revision and architecture give the same image
  digest. A contract test builds each image twice and compares.
- **Tags.** A release `vX.Y.Z` pushes `X.Y.Z` (never re-pushed with another
  digest), `X.Y` and `latest`. A prerelease `vX.Y.Z-<pre>` pushes
  `X.Y.Z-<pre>` and `next`. An image with variants appends the variant as the
  last component of each of those tags (`X.Y.Z-llm`, `latest-llm`,
  `X.Y.Z-rc1-llm`) and has no tag without a variant. Variant names never
  match a prerelease identifier. Dry runs push nothing. The release lists
  each index digest in its notes and in the release asset
  `server-images.json`.
- **Signed and attested.** The publish job signs each index digest with
  cosign, keyless, as the `release.yml` workflow of a `v*` tag, and attaches
  a CycloneDX SBOM and SLSA v1 provenance as signed attestations. The docs
  give the `cosign verify` command with the identity to check. Each
  signature's entry in the public Sigstore Rekor log names the repository
  `agent-harbor/agent-harbor`, which is internal, the workflow path and the
  tag. That log is public and permanent. The operator accepted this
  disclosure (bpp-answers-2026-11-29-si.md SI7).
- **Third-party licenses.** An image variant that ships proprietary
  third-party libraries (the CUDA variants: NVIDIA's CUDA Toolkit EULA,
  Attachment A, and the cuDNN Supplement) is pushed only after a license
  record for that variant, approved by the operator, is committed beside its
  recipe. Until then it is built and tested but not published. The image
  keeps those libraries' license files and notices. The records so far
  ([Inference-Node.md](Inference-Node.md) § Packaging and build, IN-REQ10):
  - **Inference node `llm`: approved 2026-11-29 by ZK.** The
    image carries only the shared CUDA runtime libraries that Attachment A of
    the CUDA Toolkit EULA lists as distributable: `libcudart`, `libcublas`
    and `libcublasLt` (`libnvblas` is also allowed). It holds, in
    `/usr/share/licenses/nvidia-cuda/`, the CUDA EULA, a NOTICE, and a
    CycloneDX SBOM with one entry per NVIDIA component. A closure test
    refuses any NVIDIA header, static library or tool, `cuda_cccl` (its
    headers are under the EULA), and any CUDA library outside that list; it
    is proven to refuse a fixture closure that holds `cuda_cccl`. The EULA's
    condition that the image not redistribute the SDK as a stand-alone
    product is accepted as a residual risk.
  - **Inference node `voice` and `all`: approved 2026-11-29 by ZK.** Every
    NVIDIA file comes from PyTorch's `nvidia-*` wheels, from Triton, or from a
    wheel that vendors one (`ctranslate2`'s cuDNN; `torchvision`'s `libcudart`
    and `libnvjpeg`). The image keeps only the runtime shared libraries that
    Attachment A lists, the cuDNN and cuSPARSELt shared libraries (their
    supplements allow them), and NCCL and NVTX, which are open source. It
    removes headers, static libraries, Triton's NVIDIA tools (`ptxas`,
    `cuobjdump`, `nvdisasm`) and every library Attachment A does not list.
    `/usr/share/licenses/nvidia/` holds each wheel's license text and a
    CycloneDX SBOM with one entry per NVIDIA wheel and per vendored library.
    A closure test refuses anything outside that list; it is proven against
    the unstripped CUDA runtime wheel. Accepted: `torch.compile` and Triton
    kernels cannot run in the image, and the SDK licenses' conditions are a
    residual risk, as for `llm`.
  - The hub and LLM proxy images carry no NVIDIA code.
- **User.** uid and gid 65532; no capability; works with a read-only root
  filesystem plus the `--tmpfs` mounts the role's docs declare.
- **Data.** One volume per role (the paths in the table). The image creates
  its directories with the owners and modes the role's spec requires. Models
  are never in an image.
- **Secrets.** Only as mounted files under `/run/secrets/`, owned by 65532
  and not readable by others. No documented example puts a secret in an
  environment variable or in argv.
- **Health.** A Docker `HEALTHCHECK` that runs the role's own binary
  (`ah server healthcheck`, `llm-api-proxy serve-remote healthcheck`,
  `ah-inference-node healthcheck`).
- **Updates.** An update replaces the container with the new version's,
  on the same volume. Nothing in a container downloads or activates another
  version of itself. The hub's and the proxy's stance is the one in
  [Packaged Component Upgrade Stance](#packaged-component-upgrade-stance):
  restart, not hot hand-over. A hub update follows the hub/client order of
  [Live-Upgrades.md](Live-Upgrades.md) (LU-REQ13). Rolling a hub back over
  a database migration is not supported until LU-REQ15 is met.
- **Documentation.** One page per role, for that role only, with a one-line
  `docker run`, an optional compose snippet, the volume, the secrets, the
  ports, the GPU flags where the role needs a GPU (`--gpus all`, or
  `--device nvidia.com/gpu=all` with CDI), and the update and verify
  commands.

**The hub image, until its hub changes land.** Three `ah server` changes are
fm-mgr's, each a spec amendment of its own: `ah server start --rest-tls-dir`
(HTTPS on the REST listener), a first-start initialisation that needs no
shell, and `ah server healthcheck`. Until they land (_Approved 2026-12-04 by ZK (BPP 2026-12-04 item 3)._):

- The hub image serves REST and the WebUI over plain HTTP, on loopback only.
  Its one-liner publishes port 3001 on `127.0.0.1` alone. To reach it from
  another host, put your own TLS reverse proxy in front of it.
- The owner runs the first-start step once, without a shell, as
  `docker exec ah-hub ah server bootstrap-token --init`, and then reads the
  token with `docker exec ah-hub ah server bootstrap-token`.
- The hub image has no `HEALTHCHECK`, because without a shell or curl no
  other probe can run.
- A proxy cannot verify tokens against that hub over the network, because
  `--token-verifier server:URL` accepts `http://` only to a loopback host
  ([LLM-Request-Capture.md](LLM-Request-Capture.md)). It does so only from the
  hub's network namespace, with `server:http://127.0.0.1:3001`.

**The proxy's CA key.** RLP-REQ3 and Q62
([Remote-LLM-Proxy-Trust.md § A headless Linux proxy host](Remote-LLM-Proxy-Trust.md#a-headless-linux-proxy-host))
ask for a systemd encrypted credential or the OS store, and a container has
neither. The `llm-proxy` image keeps `ca-key.pem` (mode 0600) in its volume,
and `serve-remote` warns about that at every start. The operator accepted
this fallback for the container (bpp-answers-2026-11-29-si.md SI12). The
proxy image's docs state the limit: host root and members of the `docker`
group can read the key. The matching "container" row in Q62's table is
pending fleet-proxy's agreement and is not yet in Remote-LLM-Proxy-Trust.md.

The one-liners the docs give, for this release's version:

```sh
docker run -d --name ah-hub --restart unless-stopped -p 127.0.0.1:3001:3001 -p 4433:4433/udp -v ah-hub:/var/lib/ah -e AH_EXECUTOR_GATEWAY_URL=https://hub.example.com:4433 ghcr.io/agent-harbor/hub:<ver>
docker run -d --name ah-llm-proxy --restart unless-stopped -p 18443:18443 -v ah-llm-proxy:/var/lib/ah-llm-proxy -v /etc/ah/proxy-service-token:/run/secrets/service-token:ro -v /etc/ah/proxy-vault-passphrase:/run/secrets/vault-passphrase:ro ghcr.io/agent-harbor/llm-proxy:<ver> --public-name proxy.example.com --token-verifier server:https://hub.example.com:3001 --server-ca-cert /var/lib/ah-llm-proxy/hub-ca.pem
docker run -d --name ah-inference --restart unless-stopped --gpus all --cpu-shares 8192 --tmpfs /tmp -p 8769:8769 -p 8080:8080 -v ah-inference:/var/lib/ah-inference -v /etc/ah/inference-node-key:/run/secrets/inference-node-key:ro ghcr.io/agent-harbor/inference-node:<ver>-llm
```

The hub line is the interim, loopback-only form above. When
`ah server start --rest-tls-dir` lands, it publishes `-p 3001:3001`. The
proxy line verifies tokens against a hub served over HTTPS. The inference
node's one-liners are those of
[Inference-Node.md § Packaging and build](Inference-Node.md#packaging-and-build);
the line above is its `llm` variant.

**Relation to the cloud appliance.** The `hub` image and the
One-Click-Cloud-Launchers appliance images (`AgentHarborOssHub` and the
other providers' images) are built from the same release tag and run the
same `ah server start`, with the same `/var/lib/ah` layout. The appliance is
a whole machine (TLS through nginx and ACME, the data disk, PostgreSQL,
backups, first-boot units) and stays the launchers' image, owned by fm-mgr.
The `hub` image is the hub process alone, for hosts that already run
containers. Neither replaces the other, and the launchers do not use the
`hub` image.

---

## Electron Build Outputs

Every Electron release target (macOS, Windows x64 and arm64, Linux x64 and arm64)
builds with `yarn build:dev` in `electron-app/`: the shared libraries, the main
process, one self-contained bundle per preload, and the onboarding and Health
renderers. A failed step fails the release; no build step may ignore a failure.
`electron-app/scripts/check-build-outputs.mjs` lists the outputs the windows load.
It runs at the end of the build and again in electron-builder's `beforePack` hook, so
a package cannot ship without them, whichever recipe produced it.

A Nix output that a release recipe copies stays rooted until the copy has finished
(`scripts/lib/nix-gc-roots.sh`). Any Nix command on the host can start an automatic
garbage collection, and an output with no root does not survive one.

### Version and revision stamp

<!-- BPP-M2w (c2), option (c). Text approved by Zahary Karadjov on 2026-11-25
(bpp-answers-2026-11-25.md; bpp-m2w-c2-version-stamp-question.md). Amended
with the implementation, 2026-11-25, and reported to the operator: in
"Checked", a dry run's expected version is the version the job built at
(`0.0.0-dev` only for the macOS app; the Linux and Windows apps build at
`electron-app/package.json`'s version), where the approved text said
`0.0.0-dev` for every dry run; and in "Revision", the electron-builder stamp
is set by the `beforePack` hook rather than on each recipe's command line,
because electron-builder's argument parser turns an all-digit revision into
a number. -->

Every Electron release target reports the release version and the source revision it
was built from: the macOS app (electron-builder and Nix-built), Windows x64 and arm64,
and Linux x64 and arm64. The Background Process status, its problem reports, the
Health window and the About text all show the same value, `<version> (<revision>)`.

- **Version.** The main process reads it with `app.getVersion()`, which is the
  `version` of the packaged app's `package.json`. That is `electron-app/package.json`,
  which the release bump sets and which must equal the Cargo workspace version. A
  release dry run from a branch builds the macOS app at `0.0.0-dev`, and says so.
  The macOS recipe passes that version to electron-builder as `extraMetadata`, so
  it too edits no tracked file.
- **Revision.** The 12-character commit the build was made from. It is written into
  the packaged app's `package.json` as `agentHarbor.revision` when the app is packaged:
  by electron-builder's `extraMetadata` in every electron-builder recipe, and by
  `nix/macos-app.nix`, from the same revision it stamps into Info.plist as
  `AgentHarborSourceRevision`. A development run that has no packaged value reports
  `unknown`. The electron-builder stamp is set by the `beforePack` hook
  (`electron-app/build-resources/source-revision.cjs`), which every recipe passes
  through. It takes `AH_SOURCE_REVISION` when that is set, and otherwise git's `HEAD`,
  and refuses to package when it gets no commit. The Nix-built app carries the stamp
  only when it is built from a clean commit.
- **No build edits a tracked file to stamp it.** Release-channel outputs refuse a dirty
  tree, so a stamp written into the source tree could only come after the last of them.
  The main-process bundle carries no version or revision, so it stays cacheable.
- **Checked.** The release jobs read the stamp back from the packaged app
  (`scripts/check-electron-app-stamp.py`): the version must equal the tag, or in a dry
  run the version the job built at (`0.0.0-dev` for the macOS app,
  `electron-app/package.json`'s for the others), and the revision must be the job's
  commit. A mismatch or `unknown` fails the job.

### The AppImage runtime and the electron-builder toolset

> **Status: Approved 2026-11-16 by Zahary Karadjov (operator answer in the bg-packaging driver session).**
> This is the build half of design D in
> [Agent-Harbor-GUI.md § Our own AppImage runtime](Agent-Harbor-GUI.md#our-own-appimage-runtime-design-d),
> which holds the facts (D1 to D10) this rests on. Implemented 2026-11-16
> (BPP-M2i deliverable 5); the macOS and Windows verification in a release
> dry run (deliverable 6) is pending. Amended during implementation: how the
> recipes get the toolset (approved 2026-11-16 by Zahary Karadjov), the build
> details of the runtime, and the Windows variables (BPP-M2i Spec Changes). Amended 2026-11-16 by the
> operator's decision (Zahary Karadjov): the runtime's source carries a
> second fix, for the extract-and-run cleanup, with its own test and upstream
> pull request.

The Linux AppImage is built by electron-builder 26.18.1 with
`toolsets.appimage: "1.0.3"`. electron-builder takes the whole toolset from
the directory named by `APPIMAGE_TOOLS_PATH` (D3). That directory is a Nix
output, so the runtime at the start of every AppImage is one we built from a
pinned source.

**The runtime** (`nix/appimage-runtime.nix`, flake packages
`appimage-runtime-x86_64` and `appimage-runtime-aarch64`). The source is the
commit of our fork of AppImage/type2-runtime that carries the two fixes of
the GUI spec's change 3 (the teardown fix and the extract-and-run cleanup
fix), each a commit with its regression test, fetched with a fixed hash. The derivation follows upstream's
`scripts/common/install-dependencies.sh`, `src/runtime/Makefile` and
`scripts/build-runtime.sh` (D7), restated in Nix; upstream's scripts are not
run, because they download over the network. It builds:

- libfuse 3.15.0 (upstream's tarball and SHA-256
  `70589cfd…2ca0`), with upstream's `patches/libfuse/mount.c.diff`, as a static
  library;
- squashfuse 0.5.2 (SHA-256 `db0238c5…43d3`, as upstream pins it),
  statically;
- the runtime against those and nixpkgs' `pkgsStatic` zstd, zlib and
  mimalloc, with musl, as a static PIE with upstream's `data_sections.ld`. It
  is compiled with clang, as upstream's Makefile sets: its `-Wall -Werror`
  holds with clang, and GCC 15 rejects `runtime.c` (`-Wformat-overflow`). The
  build compares the Makefile's `CFLAGS` and `LIBS` lines with the ones it
  restates and fails when upstream changes them. No `RUNPATH` is written (a
  static PIE loads nothing). The binary is then stripped, its debug
  information is kept as the `debug` output, and `AI\x02` is written at
  offset 8.

The `version` file, which `--appimage-version` prints, is the fork's commit
URL. Each architecture is built natively on its own host, and with
`pkgsCross.aarch64-multiplatform-musl` or `pkgsCross.musl64` on the other
(libfuse's configure-time test program then runs under the emulator, as
nixpkgs' fuse3 does), so either host can build both images. The same
derivation built from the upstream commit under the fork's is
`passthru.unpatched`, the negative control of the runtime teardown test and
of the extract-and-run cleanup test. Upstream builds with Alpine's packages of zstd, zlib and
mimalloc, so our binary is not byte-identical to upstream's even without the
patch; it is reproducible from its own inputs.

**The toolset** (`appimage-toolset`): the layout electron-builder reads for a
toolset other than `0.0.0` (D3):

| Path                                    | Content                                                                                                         |
| --------------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| `mksquashfs`                            | nixpkgs `squashfsTools` (4.7.5, gzip and zstd), for the build host                                              |
| `desktop-file-validate`                 | nixpkgs `desktop-file-utils`; electron-builder only checks that it exists                                       |
| `runtimes/runtime-x64`, `runtime-arm64` | Our runtime, both architectures                                                                                 |
| `lib/x64`, `lib/arm64`                  | Copied unchanged from electron-builder-binaries `appimage@1.0.3` (fetched with its SHA-256 `84021a78…7665`, D4) |
| `agent-harbor-toolset.json`             | The manifest: each runtime's SHA-256, the fork commit, the source hashes and the `appimage@1.0.3` asset hash    |

**How electron-builder gets it.** The Linux AppImage recipes
(`build-electron-linux-*`) set `APPIMAGE_TOOLS_PATH` to the toolset's store
path. They depend on `just build-appimage-toolset`, which builds it with
`nix build .#appimage-toolset`, keeps it as a GC root at
`.result/appimage-toolset` and runs the toolset check on it. (Approved
2026-11-16 by Zahary Karadjov. The earlier approved text had the Nix dev
shell build and root it. That would put a cross build
and a GitHub fetch in front of every entry into the shell, by every Linux CI
job and developer, for what only the Electron Linux recipes use.) They no
longer set
`USE_SYSTEM_MKSQUASHFS` or `USE_SYSTEM_7ZA`, which electron-builder 26 does
not read (D5). They keep `USE_SYSTEM_FPM`, and they set
`ELECTRON_BUILDER_7ZIP_PATH` to nixpkgs' 7-Zip should a Linux target need
one. `beforePack.cjs` (through `build-resources/appimage-toolset.cjs`)
refuses a Linux build without `APPIMAGE_TOOLS_PATH`, with a relative one,
with a directory that is not our toolset, with a toolset whose runtime does
not match its manifest, or with a `toolsets.appimage` other than `"1.0.3"`.
After electron-builder, the recipe compares the image's first bytes with the
runtime for its architecture (`scripts/appimage-toolset.py verify-release`),
and a mismatch fails the build.

**Into the release.** electron-builder names the x64 AppImage
`Agent Harbor-<version>.AppImage`, with no architecture, and the arm64 one
`Agent Harbor-<version>-arm64.AppImage`. electron-builder makes no Linux `.deb` or
`.rpm` ([Package Hierarchy](#package-hierarchy)). GitHub publishes the AppImage as
`Agent.Harbor-<version>[-arm64].AppImage`, replacing the space. Each Electron
Linux release job copies its architecture's AppImage into its artifact with
`just collect-electron-artifacts <arch>`
(`scripts/collect-electron-artifacts.sh`), which takes the AppImage by the
rule `verify-release` uses (`scripts/appimage-toolset.py release-images`), so
the image collected is the image checked. It requires exactly one AppImage
of that architecture in `release/<version>/` and copies nothing otherwise, and
the release's `verify-electron-linux` job requires it in the x64 artifact before
it verifies it. Until
2026-11-18 the collector matched only AppImage names that carry an
architecture, so no release up to v0.6.17 carried the x64 AppImage
([issue](../issues/2026-11-18-collect-electron-artifacts-misses-the-x64-appimage-so-no-release-carries-it.org);
`tests/collect_electron_artifacts_test.py`).

**Verification.** The flake's `checks` build both runtimes and the toolset.
For each runtime they check a static PIE with no `PT_INTERP`, no `DT_NEEDED`
and no `RUNPATH`, the right ELF machine, the magic bytes, the `.appimage`
and `.static` markers, the four zero-filled sections of D7 at their sizes,
and the version string: `--appimage-version` is run for the host's
architecture, and the other's binary must contain the fork's commit URL
(`scripts/appimage-toolset.py verify-toolset`, also run by
`tests/appimage_toolset_test.py`). `nix build --rebuild`
must reproduce each runtime bit for bit. No release signature exists for our
binary. Its provenance is the fixed-hash fork commit and inputs, recorded in
the manifest. electron-builder embeds no update information or signature
into the image (D7). The behavioural tests are the runtime teardown test, the
extract-and-run cleanup test and the Incus run of
[the GUI spec's design D](Agent-Harbor-GUI.md#our-own-appimage-runtime-design-d).

**Other platforms.** electron-builder 26 is one version for every target, so
the macOS DMG and pkg and the Windows MSI are built by it too (D5).
On Windows, `scripts/materialize-electron-builder-cache.sh` and the
`electron-builder-*` catalog packages in `repro.nim` no longer matched the
cache layout. The script is replaced by
`scripts/electron-builder-windows-toolsets.sh`, which the
`build-electron-windows-*` recipes run electron-builder through. It sets the
variables electron-builder 26 reads to the realized prefixes
(`REPRO_PREFIX_*`): `SIGNTOOL_PATH` to `windows-10/x64/signtool.exe` of
`electron-builder-win-code-sign`, the one the default `winCodeSign` toolset
picks. (Until the MSI-only decision of 2026-11-25 it also set
`ELECTRON_BUILDER_NSIS_DIR` and `ELECTRON_BUILDER_NSIS_RESOURCES_DIR` for the
NSIS target, from the `electron-builder-nsis` packages, which are no longer
declared.) A prefix that lacks that file fails the build; an unset one is
reported, and electron-builder downloads that toolset and checks its
built-in SHA-256, as 25 did with an empty cache.
`ELECTRON_BUILDER_WINDOWS_KITS_PATH` is not set: 26.18.1 reads it only for
AppX and for a non-default `winCodeSign` toolset. WiX has no variable in
26.18.1 (`MsiTarget.js` calls `getBinFromUrl("wix-4.0.0.5512.2", …)`), so
the MSI target downloads it into `ELECTRON_BUILDER_CACHE` and checks it
against its built-in SHA-256; the `wix` package stays declared. The release
dry run of BPP-M2i settles the mapping (operator decision, 2026-11-16). `nix/macos-app.nix` does not run electron-builder, and the
lines of `electron-builder.yml` it restates are unchanged.

**Exit.** When upstream releases both fixes and our runtime teardown test and
extract-and-run cleanup test pass against the release binary,
`nix/appimage-runtime.nix` is replaced by
that binary, fetched with a fixed hash and checked against upstream's GPG
signature (`signing-pubkey.asc`). The toolset, the `beforePack.cjs` check and
the post-build check stay, so the runtime keeps a known source.

## Key Source Files

| File                                                          | Purpose                                                                      |
| ------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `electron-app/electron-builder.yml`                           | Electron packaging config (macOS, Linux, Windows targets)                    |
| `electron-app/build-resources/afterPack.cjs`                  | electron-builder hook: signs FSKit extension & embeds provisioning profiles  |
| `electron-app/build-resources/beforePack.cjs`                 | electron-builder hook: refuses a build missing a preload or renderer         |
| `electron-app/build-resources/appimage-toolset.cjs`           | beforePack's refusal of a Linux build without our AppImage toolset           |
| `nix/appimage-runtime.nix`                                    | Our type2-runtime build and the electron-builder AppImage toolset            |
| `upstream-patches/type2-runtime-*/`                           | The runtime's two fixes, prepared as upstream pull requests (`SERIES.md`)    |
| `scripts/appimage-toolset.py`                                 | Checks the toolset, and that an AppImage starts with its runtime             |
| `scripts/collect-electron-artifacts.sh`                       | Copies one AppImage, `.deb` and `.rpm` of an architecture into the release   |
| `scripts/electron-builder-windows-toolsets.sh`                | Points electron-builder's Windows toolsets at the realized packages          |
| `electron-app/scripts/check-build-outputs.mjs`                | The list of run-time outputs the windows load, and the check of it           |
| `electron-app/build-resources/entitlements.mac.plist`         | macOS host app entitlements (Electron + app group)                           |
| `electron-app/build-resources/entitlements.mac.inherit.plist` | Electron helper entitlements (JIT + unsigned-memory only)                    |
| `electron-app/src/main/ah-webui-subprocess.ts`                | Runtime `ah` binary resolution                                               |
| `nix/packages.nix`                                            | Package derivations, composition, portable/musl builds, sandbox-tools        |
| `nix/macos-app.nix`                                           | Nix-built `Agent Harbor.app` (`agent-harbor-macos-app`)                      |
| `scripts/assemble-macos-app.py`                               | Turns Electron.app into `Agent Harbor.app` without electron-builder          |
| `scripts/bundle-macos-dylib-closure.sh`                       | Makes the bundled CLI relocatable (copies and rewrites its dylib closure)    |
| `packaging/nfpm/`                                             | Linux package configs (agent-harbor, -fs, -ai-tools)                         |
| `packaging/homebrew/agent-harbor.rb.cask`                     | Homebrew cask (the CLI-only formula is retired)                              |
| `packaging/dmg/`                                              | DMG background image and branding                                            |
| `scripts/build-macos-bundle.sh`                               | SwiftUI app bundle assembly (dev-only, 6-step pipeline)                      |
| `scripts/build-dmg.sh`                                        | DMG creation with drag-to-Applications layout                                |
| `scripts/notarize-local.sh`                                   | Local notarization pipeline (rcodesign)                                      |
| `scripts/verify-macos-signing.sh`                             | Signing and notarization verification                                        |
| `.github/workflows/nix-ci.yml`                                | Install-script previews (per branch)                                         |
| `.github/workflows/install-script-distro-test.yml`            | The install script's distribution test, nightly and on dry runs              |
| `scripts/nix-pkg-build.sh`                                    | Unified Nix build/eval/stats/metadata/comment helper used by CI              |
| `scripts/bundle-install-script.sh`                            | Bundles `install/` behind a POSIX `sh` entry, with build provenance          |
| `.github/workflows/release.yml`                               | CI release pipeline (all platforms)                                          |
| `apps/macos/AgentHarbor/AgentHarbor/CLISymlinkHelper.swift`   | First-launch `/usr/local/bin/ah` symlink (SwiftUI, to be ported to Electron) |
| `adapters/macos/xcode/AgentHarborFSKitExtension/`             | FSKit extension source and entitlements                                      |
