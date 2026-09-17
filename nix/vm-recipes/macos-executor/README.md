<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- cspell:words tccd csreq sysadminctl automationmodetool automationmode testmanagerd coreautha keychain keychains SkyLight adhoc dscl launchd launchctl screencapture sqlite3 tart sshpass pregranted PPPC notarised unprovisioned vmonly otool dylib dylibs onnxruntime tccutil -->

# macOS managed executor image (M0.d)

The macOS side of the computer-use substrate. This is the versioned image the
coding agent selects when it needs `isolated_executor_session` mode on macOS:
a dedicated `agent-harbor` account, the session-creation method M0.c selected,
and TCC permissions already granted to the signed Agent Harbor bundle identity
so that no human ever clicks a consent dialog.

| File                                | Role                                                                |
| ----------------------------------- | ------------------------------------------------------------------- |
| `image.json`                        | The definition. Everything else derives from it.                    |
| `provision-macos-executor-image.sh` | In-guest, idempotent provisioner.                                   |
| `build-macos-executor-image.sh`     | Host-side builder: clone the pinned base, boot it, provision, stop. |

Verified by `just computer-use-macos-managed-executor-image`
(`tests/computer-use/e2e_macos_managed_substrate_reports_pregranted_permissions.sh`).

## Build it

```bash
cargo build -p ah-cli --bin ah          # an arm64 macOS `ah`
nix/vm-recipes/macos-executor/build-macos-executor-image.sh \
    --ah-binary "$(cargo metadata --format-version 1 --no-deps \
                     | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/debug/ah" \
    --keep-running

AH_MACOS_EXECUTOR_VM=ah-macos-executor just computer-use-macos-managed-executor-image
```

The builder refuses VM names belonging to other fleets (`repro-vm-…`), writes
SSH host keys to a throwaway file rather than `~/.ssh/known_hosts`, and never
runs anything on the host that mutates host state. Everything invasive happens
inside the guest.

Two things the builder has to do that are easy to miss:

- **It ships the binary's Nix closure.** A dev-shell `ah` links `libiconv` by
  absolute `/nix/store` path and finds `onnxruntime` through an `LC_RPATH` into
  the store. The guest has Nix but not those paths, and a missing one kills the
  launchd job with `OS_REASON_DYLD` and nothing else. The builder derives the
  closure from `otool -L`/`otool -l` plus `nix-store -qR` and extracts it in the
  guest. (Building the workspace _inside_ a 50 GB guest is not an option; the
  binary is built on the host and copied in.)
- **It hands the job's log files to the account.** launchd creates
  `StandardOutPath`/`StandardErrorPath` as root; a job running as another user
  then cannot open them, and the only symptom is `last exit code = 78:
EX_CONFIG` with no message anywhere. The provisioner `chown`s both files.

Note that both of these are guest-side properties of _this_ delivery mechanism,
not of the image concept: an image that shipped a properly bundled, relocatable
`ah` would need neither.

## What is actually pre-granted, and what is not

This is the part worth reading carefully, because "pre-granted permissions" is
easy to claim and hard to earn.

### The mechanism

macOS offers exactly three ways to hold a TCC permission without a human
clicking a dialog:

1. **An MDM configuration profile (PPPC).** Requires supervision/enrolment and
   a signing identity for the profile. Not available in a tart guest, and
   `Computer-Use.md` already rules PPPC out for Screen Recording.
2. **A notarised Apple Developer identity plus a first-run consent** — which is
   still a human click, so it does not solve the problem either.
3. **Writing the TCC database directly**, which requires SIP to be off.

The image uses (3), and it works because **the tart base image ships with SIP
disabled**. Confirmed on the pinned base: `csrutil status` reports
`System Integrity Protection status: disabled`. The provisioner refuses to run
if SIP is enabled, because on such a host this approach is not merely
discouraged — it is impossible.

### What "signed bundle identity" means here

TCC does not key a decision on a path or on a bundle-ID string. It stores a
code-signing requirement (`csreq`) and validates the calling code against it.
So the image needs a code identity that is _stable across rebuilds_ and
_expressible as a requirement_.

The provisioner generates a self-signed code-signing certificate inside the
guest, keeps it in a dedicated keychain, and signs
`/opt/agent-harbor/AgentHarbor.app` (bundle identifier `dev.agentharbor.ah`)
with it. The resulting designated requirement is

```text
identifier "dev.agentharbor.ah" and certificate leaf = H"<sha1 of the cert>"
```

and that exact requirement is what goes into the `csreq` column. This is
deliberately _not_ an Apple Developer identity: the image build must be
reproducible without secrets, and TCC does not care whether the anchor is
Apple — it only checks the requirement it was given. It does mean the identity
is image-local; a production fleet would substitute a real Developer ID here
and the rest of the mechanism is unchanged.

The binding is real, not nominal. Re-signing the same bundle, with the same
bundle identifier, using a _different_ self-signed certificate makes the same
grant stop applying: `doctor` flips from `supported`/`granted` to
`unavailable`/`accessibility_permission_denied`. Re-signing with the pinned
identity restores it.

### The blanket sshd grant, and why the image removes it

The tart base image ships allow rows with a **NULL code requirement** for
`/usr/libexec/sshd-keygen-wrapper` — `kTCCServiceAccessibility`,
`kTCCServiceScreenCapture`, `kTCCServicePostEvent` and `kTCCServiceAppleEvents`
— in both the system and the per-user TCC databases.

TCC attributes a decision to the _responsible process_, not to the caller. A
process launched from an SSH session is attributed to sshd. So on an
unprovisioned guest, `ah desktop doctor --json` reports

```json
{ "feature": "accessibility-permission", "state": "supported", "details": "granted" }
```

with no Agent Harbor grant anywhere in the database. That result looks exactly
like success and means nothing about Agent Harbor. It also hands full desktop
automation to anything that can open an SSH session.

The image therefore deletes those rows. The verification test asserts they are
gone, and separately asserts that the _same signed binary_ run as an ordinary
SSH child is **denied** — so a pass is only reachable when the grant is bound
to the Agent Harbor identity.

### Why doctor runs through launchd

The same attribution rule is why the image does not invoke `doctor` over SSH.
A launchd job is its own responsible process, so TCC evaluates the job's own
code identity — the signed bundle — and the pre-granted row applies. The
`dev.agentharbor.desktop-doctor` LaunchDaemon runs as `agent-harbor` and writes
its JSON to `/var/log/agent-harbor/doctor.json`; `/usr/local/bin/ah-executor-doctor`
kicks it and prints the result. This is also the shape the executor itself runs
in, so the test measures the production attribution path rather than a
convenience path.

### Grant status, service by service

| Service                    | Row installed | Exercised end to end | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| -------------------------- | ------------- | -------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kTCCServiceAccessibility` | yes           | **yes**              | `ah desktop doctor --json` inside the image reports `accessibility-permission: supported / granted`, and the four AX-gated features with it.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `kTCCServiceScreenCapture` | yes           | no                   | Nothing in the image can exercise it yet. `screencapture(1)` exits **1** with `could not create image from display` **regardless of the grant** — measured four ways: as the system daemon (root, and as `agent-harbor`), as `admin`, and inside the console user's Aqua session via `launchctl asuser 501`. `gui/501` _exists_ and it still fails, so the blocker is that a `--no-graphics` guest has **no display at all**, not merely that `agent-harbor` lacks an Aqua session. The error is display acquisition, not permission — identical with and without the grant. An Aqua session (M0.c Stage B) is necessary but may not be sufficient; a virtual display looks to be required too. |
| `kTCCServicePostEvent`     | yes           | no                   | Needed for cross-session `CGEvent` synthesis. `doctor` does not probe it, and there is no second session to post into until Stage B.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `kTCCServiceListenEvent`   | yes           | no                   | Needed for event taps. Same situation.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |

"Row installed" is a real property and the test checks it (present, `auth_value = 2`,
non-NULL `csreq`). It is not the same as "proven to work", and this table keeps
the two apart on purpose.

### Durability

The grants survive a guest reboot: all four rows and the `doctor` result are
unchanged after `shutdown -r now`, which is what makes this an image property
rather than a session one.

### Living with `tccd`

`tccd` keeps the database in memory and writes its own copy back when it
restarts. Two consequences worth knowing before debugging this image:

- **Editing `TCC.db` under a running `tccd` is not reliable.** Deleting a row
  (or even `tccutil reset`-ing it) can be undone the next time `tccd` restarts
  and flushes its cached state. Provisioning works because it writes and then
  restarts `tccd`, which on a fresh guest has nothing cached to overwrite it
  with. If you are hand-testing revocation, expect the row to come back.
- **`tccd` writes deny rows of its own.** Once an SSH child has been refused,
  a `kTCCServiceAccessibility` row for `sshd-keygen-wrapper` reappears with
  `auth_value = 0`. That is the desired posture, so the test asserts the absence
  of _allow_ rows for that client, not the absence of rows.

The test's identity assertion is correspondingly strict: it compares the
bundle's live designated requirement against the one the provisioner recorded in
`/opt/agent-harbor/image-manifest.json`, so a bundle re-signed under the same
identifier by a different certificate is reported as drift rather than accepted.

## Automation Mode

`automationmodetool enable-automationmode-without-authentication` is an M3.a
host precondition; without it `testmanagerd` refuses and the XCTest runner dies
60 s later with `Timed out while enabling automation mode`.

The tool performs its own `AuthorizationCopyRights` for `system.privilege.admin`,
whose rule has `authenticate-user = true`. Run under `sudo` it therefore prompts
`Enter the password for user 'root':` — and root's password is unset on this
image, so the prompt can never be answered and provisioning hangs. Running it as
the unprivileged admin account and feeding that account's password on stdin is
the path that works headlessly, and is what the provisioner does. The setting
persists in `/var/db/com.apple.dt.automationmode`; the tool's no-argument output
reports it, and the test asserts it.

### The Secure Input pitfall

M3.a records that a stale `coreautha` LocalAuthentication dialog left on screen
holds **Secure Input** (visible as `kCGSSessionSecureInputPID` in
`CGSessionCopyCurrentDictionary`) and blocks Automation Mode from ever being
granted, with the same 60 s timeout and no other diagnostic. The image avoids
creating one: nothing in provisioning raises a LocalAuthentication prompt —
Automation Mode is authenticated on stdin, and TCC is pre-granted rather than
prompted, which is the only other thing that would have raised a dialog. There
is no way to _assert_ the absence of Secure Input from a system-domain job,
because reading it needs a session dictionary and therefore a GUI session; that
assertion belongs with Stage B.

## Session creation

The image records M0.c's selected method (approach (a), the private SkyLight
API) in `image.json` and stages it in the guest at
`/opt/agent-harbor/session-creation/`, together with the guarded helper source
`macos_skylight_session_roundtrip_vmonly.c`:

```c
SLSCreateLoginSessionWithDataAndVisibility(NULL, 0, /*visibility=*/0, &sid, 0);  /* off-console */
SLSReleaseSession(sid);                                                          /* async, poll for the shrink */
```

`visibility` is a bitmask; bit 0 is `foreground` and takes the console. A
session created with it **cannot be released** and churns as a loginwindow, so
the one-argument `SLSCreateLoginSession`, which hardcodes that bit, must never
be used. The verification test asserts that neither it nor any console-switch
entry point appears in the provisioner.

**Provisioning does not create a session.** Turning the off-console session into
a full interactive `agent-harbor` Aqua login — `gui/<uid>`, a heartbeat
LaunchAgent, Appium/NSAccessibility reachability, capture, RustDesk attach — is
M0.c Stage B, and this image is the substrate that work runs on, not a
deliverable that work is part of.

## Verified on

macOS 26.5, build 25F71, arm64, SIP disabled — the pinned base
`ghcr.io/metacraft-labs/macos-tart-runner:tahoe-nix-v1`. A different macOS build
may move the TCC schema or the attribution rules; the test fails loudly rather
than skipping when it does.
