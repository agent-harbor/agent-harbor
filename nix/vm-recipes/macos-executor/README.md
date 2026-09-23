<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- cspell:words tccd csreq sysadminctl automationmodetool automationmode testmanagerd coreautha keychain keychains SkyLight adhoc dscl launchd launchctl screencapture sqlite3 tart sshpass pregranted PPPC notarised unprovisioned vmonly otool dylib dylibs onnxruntime tccutil kcpassword subrole softwareupdate wtmp -->

# macOS managed executor image (M0.d)

The macOS side of the computer-use substrate. This is the versioned image the
coding agent selects when it needs `isolated_executor_session` mode on macOS:
a dedicated `agent-harbor` account, the session-creation method M0.c selected,
and TCC permissions already granted to the signed Agent Harbor bundle identity
so that no human ever clicks a consent dialog.

| File                                               | Role                                                                                           |
| -------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `image.json`                                       | The definition. Everything else derives from it.                                               |
| `provision-macos-executor-image.sh`                | In-guest, idempotent provisioner.                                                              |
| `build-macos-executor-image.sh`                    | Host-side builder: clone the pinned base, boot it, provision, stop.                            |
| `ci-macos-executor-suites.sh`                      | Unattended driver: build fresh, reach the first console login, run the live suites, tear down. |
| `../../../scripts/publish-macos-executor-image.sh` | Push the built image to ghcr.io and record the tag + digest in `image.json`.                   |

Verified by `just computer-use-macos-managed-executor-image`
(`tests/computer-use/e2e_macos_managed_substrate_reports_pregranted_permissions.sh`).

## Build it

```bash
cargo build -p ah-cli --bin ah          # an arm64 macOS `ah`
nix/vm-recipes/macos-executor/build-macos-executor-image.sh \
    --ah-binary "$(cargo metadata --format-version 1 --no-deps \
                     | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/debug/ah" \
    --keep-running

# Console auto-login only takes effect on the NEXT boot, and the builder does
# not reboot. Without this the console user is still `admin`, and the M3.c
# contract test correctly fails at "the executor account holds a long-lived
# Aqua session". Reboot ONCE, then wait for the guest to come back.
#
# Once, exactly. The provisioner has no reboot of its own, and a SECOND boot
# reaches the executor account's second console login, which breaks the
# accessibility tree the same way a stale guest does -- with no Setup Assistant
# process to explain it. See "Exactly one reboot" below.
sshpass -p admin ssh admin@"$(tart ip ah-macos-executor)" sudo shutdown -r now

AH_MACOS_EXECUTOR_VM=ah-macos-executor just computer-use-macos-managed-executor-image
```

> **Always build a fresh guest.** Re-provisioning one that has already reached
> the login window cannot suppress Setup Assistant — that suppression only lands
> before the executor account's first console login. A redeployed guest presents
> as "the fixture's window has no accessibility element", which is a stale guest,
> never a reader bug. Delete it and build again.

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

## Select it instead of building it

Building costs a 50 GB base pull, an arm64 `ah` plus its Nix closure, and about
half an hour. Once the image has been published, a run should not pay that:

```bash
nix/vm-recipes/macos-executor/build-macos-executor-image.sh --from-published --keep-running
```

That clones `artifact.repository@artifact.published.digest`, boots it, runs
`ah-executor-doctor` and provisions nothing. It **refuses to run** while
`artifact.published` is `null`. A placeholder tag would be worse than an absent
field: a consumer that pulled it would get a 404 at best and somebody else's
artifact at worst, while the recipe looked like it had a published image.

`artifact.published` is no longer null. `ghcr.io/agent-harbor/macos-executor:v0.1.0`
has been pushed; `image.json` records the tag, the digest the registry resolved
it to, the `base.digest` it was built from and the commit that produced it. The
selection path has been run end to end against that artifact.

### What state the artifact is in, and why it needs no reboot

The published image is the guest **exactly as `build-macos-executor-image.sh`
leaves it**: provisioned, stopped, and never rebooted. That is not an oversight,
it is the only shape that can be cloned safely, and it follows from the rule in
[Build fresh](#build-fresh-never-re-provision-a-guest-that-has-already-logged-in):
Setup Assistant suppression only holds until the executor account's _first_
console login, and console auto-login only takes effect on the _next_ boot. So
in an image that has never been rebooted, `agent-harbor` has never logged in —
and every clone's own first boot **is** that account's first console login.

Measured on the artifact published here, on a clone booted once and not
rebooted:

```text
CONSOLE=agent-harbor                       # stat -f%Su /dev/console
last agent-harbor | grep -c console  -> 1  # exactly one console login
```

with all five live suites at their recorded CI minima as they stood then
(29/0/0, 17/0/0, 26/0/0, 24/0/1, 10/0/0 — the first suite's definition half has
since grown by three checks, so its recorded minimum in the driver is 32). The
consequence is worth stating plainly, because the build path's instructions say
the opposite: **do not reboot a guest selected with
`--from-published`.** The one reboot in [Build it](#build-it) belongs to the
_provisioning_ path, which starts from a base whose console user is `admin`. A
selected guest is already past it, and rebooting it would be the executor
account's second console login — the `-25205` stale-guest shape, with nothing to
explain it.

Note the two digests are different things and both matter. `base.digest` pins
what the image is built _from_; `artifact.published.digest` pins what it was
built _into_. The record carries `baseDigest` as well, and the verification test
requires it to equal the current `base.digest`: re-pinning the base without
re-publishing makes the published artifact stale, and that has to be a red test
rather than a surprise three months later.

Selection is by **digest**, never by tag, because tart's OCI cache is keyed by
manifest digest with the tag stored as a symlink into it:

```text
~/.tart/cache/OCIs/ghcr.io/cirruslabs/macos-tahoe-base/latest
  -> ~/.tart/cache/OCIs/ghcr.io/cirruslabs/macos-tahoe-base/sha256:a8e1c830…
```

The digest is what tart treats as the image's identity. A tag is a label a
later push can move.

### Publishing

```bash
# Review the plan. Contacts nothing.
scripts/publish-macos-executor-image.sh --dry-run

# Do it (needs a GitHub App installation token with packages:write).
scripts/mint-app-installation-token.sh \
  | scripts/publish-macos-executor-image.sh --token-stdin --record
```

The push itself goes through `scripts/publish-base-image.sh`, the same script
the `build-and-push-ah-base-images` workflow uses, so the token is piped on
stdin and never reaches argv or the environment, and `tart logout` fires on an
EXIT trap whether the push succeeded or not. The wrapper adds three things: it
refuses to publish while the recipe directory is dirty (the record names a
commit, and a record that names the wrong commit is worse than none), it reads
the resulting digest back from the registry, and with `--record` it writes the
complete `artifact.published` object into `image.json` for review and commit.

Choosing to publish under `ghcr.io/agent-harbor/` is an operator decision, not
something a build performs on its own; the scripting exists so that decision is
a one-command, reviewable act. It has now been taken once, for
`macos-executor:v0.1.0`, from a `tart`-stopped guest straight out of the
builder. Two details of that run are worth carrying forward:

- **Push what the builder produced, nothing later.** Run the publish before the
  guest is rebooted or measured, for the reason in
  [What state the artifact is in](#what-state-the-artifact-is-in-and-why-it-needs-no-reboot).
  To satisfy yourself that the image is good _without_ spending the artifact,
  `tart clone` it locally (APFS copy-on-write, effectively free), boot and
  measure the clone, then delete the clone and push the untouched original.
- **A user PAT works as well as an App token.** `publish-base-image.sh` passes
  `--username x-access-token`, which ghcr.io accepts for either, so
  `gh auth token | scripts/publish-macos-executor-image.sh --token-stdin --record`
  is a valid substitute for `mint-app-installation-token.sh` when the operator
  already holds `write:packages`. The token still only ever travels on stdin.

## Running the live suites unattended

Every macOS computer-use suite is gated on `AH_MACOS_EXECUTOR_VM` and skips with
a stated reason without one, so on a runner with no guest they are green and
measure nothing. `ci-macos-executor-suites.sh`
(`just computer-use-macos-executor-ci`) is what makes them measure something:

```bash
just computer-use-macos-executor-ci                       # build a guest, run all five suites
just computer-use-macos-executor-ci --from-published      # select the published artifact instead
just computer-use-macos-executor-ci --suites computer-use-macos-isolated-listings
```

It builds a fresh guest, brings it to the executor account's first console
login, exports `AH_MACOS_EXECUTOR_VM`, runs the suites, and deletes the guest on
success, failure and cancellation alike. Four assertions carry the weight:

- **`last <account> | grep -c console` == 1.** This is the one that matters, and
  the only one that means the same thing on both paths. Setup Assistant
  suppression holds only until the executor account's _first_ console login; a
  second one is the `-25205` broken-accessibility shape with no Setup Assistant
  process left to explain it. The account name is read out of `image.json`, not
  spelled into the driver.
- **`kern.bootsessionuuid`** once the guest is in that login and again after the
  last suite. `kern.boottime` is not usable here — the guest's clock can be
  stepped early in a boot, which reads as a reboot that never happened. If the
  session moved mid-run, something restarted the guest and every result above it
  is void.
- **The _delta_ in `last reboot`, on the provisioning path only.** One reboot
  adds exactly one record. The absolute count says nothing: `wtmp` travels
  inside the disk image and the pinned base carries five inherited `reboot time`
  entries, so a healthy guest reads 6 before the reboot and 7 after — see
  [Check it with the login count](#check-it-with-the-login-count-not-with-last-reboot).

  An earlier revision compared that count to the literal `2` and could therefore
  never pass on any guest. It was observed failing at **7** on 2026-09-21,
  before a single suite had run. It is fixed; the delta and the console-login
  count replace it.

- **No reboot at all on `--from-published`.** The published artifact is the
  provisioned-but-never-rebooted guest, so a clone's own first boot already _is_
  the executor account's first console login. An earlier revision rebooted
  unconditionally, which made it the _second_ login — i.e. the step manufactured
  exactly the stale-guest shape the console-login assertion exists to detect.
  Also fixed; the driver now reboots only on the provisioning path, matching
  `build-macos-executor-image.sh --from-published`, which never rebooted.
- **A minimum pass count and a skip allowance per suite.** A suite whose live
  half stops seeing the guest keeps exiting 0; without these it would be
  recorded as green.

`--from-published` additionally needs the runner to have run `tart login
ghcr.io` once. `ghcr.io/agent-harbor/macos-executor` is an **internal** package
and stays one: it is a macOS system image and Apple's license does not permit
redistributing one publicly. Without a credential the registry answers 401 and
tart prints a bare `AuthFailed`, which reads like a wrong digest; the builder
now catches that and names `tart login ghcr.io` (username: a GitHub login or
`x-access-token`, password: a token with `read:packages`). It handles no token
itself — the credential is tart's, in the login keychain, one-time per host.

`.github/workflows/computer-use-macos-executor.yml` runs the definition half on
the Linux fleet and this driver on `[self-hosted, macOS, aarch64-darwin]` — the
label set the existing tart-based `build-and-push-ah-base-images` workflow uses.
It **cannot** run on a GitHub-hosted macOS runner: those are themselves
Virtualization.framework guests, GitHub documents that nested virtualization is
unsupported on them (standard arm64 and larger alike), and Apple's
nested-virtualization support (macOS 15, M3+) is on
`VZGenericPlatformConfiguration` — Linux guests — while a macOS guest requires
`VZMacPlatformConfiguration`, which has no such property. Tart's FAQ says the
same in one line: nested virtualization is supported "only for Linux VMs".

**That workflow has never been run, and one thing has to be settled before it
can be.** The driver needs the Nix dev shell — `sshpass`, `just`, `python3`,
the Rust toolchain — and the label set it targets is the _tart_ one, not the
one demonstrated to carry that shell. This repository has two disjoint
self-hosted macOS label sets and no workflow has ever needed both at once:

| Label set                                   | Demonstrated by                        | Demonstrated to have |
| ------------------------------------------- | -------------------------------------- | -------------------- |
| `[self-hosted, macOS, aarch64-darwin]`      | `build-and-push-ah-base-images`        | packer + tart        |
| `[self-hosted, nix-darwin, aarch64-darwin]` | `backstore-macos`, `nix-ci`, `release` | the Nix dev shell    |

The live job targets the first, because tart is the requirement nothing else
can substitute for. Whether a runner answering it also provides the dev shell
is an infra question, and it is the load-bearing risk in this design: if the
answer is no, the two label sets have to be reconciled before the workflow can
do anything. Nothing here fails silently if it is missing — the `Setup Nix`
step and the driver's own `command -v` guards both refuse outright — but the
first run is what turns that from a plan into a measurement.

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

| Service                    | Row installed | Exercised end to end | Notes                                                                                                                                                                                                                                                                                                                                    |
| -------------------------- | ------------- | -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kTCCServiceAccessibility` | yes           | **yes**              | `ah desktop doctor --json` inside the image reports `accessibility-permission: supported / granted`, and the four AX-gated features with it.                                                                                                                                                                                             |
| `kTCCServiceScreenCapture` | yes           | **yes**              | Exercised by M0.c Stage B: a binary signed with this image's identity, run as a LaunchAgent inside the executor account's Aqua session, captures a real 1024×768 PNG — in a `--no-graphics` guest. The earlier "no display at all" reading was wrong; see [Screen capture](#screen-capture-and-why-the-earlier-reading-was-wrong) below. |
| `kTCCServicePostEvent`     | yes           | no                   | Needed for cross-session `CGEvent` synthesis. `doctor` does not probe it, and there is no second session to post into until Stage B.                                                                                                                                                                                                     |
| `kTCCServiceListenEvent`   | yes           | no                   | Needed for event taps. Same situation.                                                                                                                                                                                                                                                                                                   |

"Row installed" is a real property and the test checks it (present, `auth_value = 2`,
non-NULL `csreq`). It is not the same as "proven to work", and this table keeps
the two apart on purpose.

### Screen capture, and why the earlier reading was wrong

This image originally recorded that a `--no-graphics` guest has **no display at
all**, and that a virtual display would therefore be needed before capture could
work. That conclusion was wrong, and it is worth writing down why, because the
evidence that produced it looked convincing.

`screencapture(1)` prints

```text
could not create image from display
```

for **every** failure to obtain a frame — including a plain TCC refusal. It is a
generic message, not a diagnosis, so it could never have distinguished "there is
no display" from "you may not look at it". Since macOS 15 the CLI sits on
ScreenCaptureKit, which _does_ tell the two apart: a refusal arrives as
`SCStreamErrorDomain` code **-3801**, "The user declined TCCs for application,
window, display capture".

Measured on the pinned base:

- **The display exists.** `CGGetActiveDisplayList` reports exactly one display,
  id 1, 1024×768, in a `--no-graphics` guest — and ScreenCaptureKit enumerates it
  as an `SCDisplay`. Booting the same guest with `tart run --vnc-experimental`,
  or with a real window, changes nothing about either number.
- **The grant alone is not enough.** Giving `/usr/sbin/screencapture` its own
  allow row and running it from its own LaunchDaemon still fails identically.
- **The session is the discriminator.** The same signed binary, carrying the same
  grant, run as a LaunchAgent inside an Aqua session, captures a real PNG. Run as
  a system LaunchDaemon it does not fail — ScreenCaptureKit simply _never calls
  back_, which is why the CLI's timeout looked like a display problem.

So capture needs two things at once: attribution to an identity holding
`kTCCServiceScreenCapture`, **and** an Aqua session. An Aqua session is
sufficient; a hypervisor-attached display is not required.

`just computer-use-macos-stage-b-session-viability` asserts both directions,
including the no-session control, so this cannot quietly regress.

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

**Provisioning does not create a session.** This image is the substrate M0.c
Stage B runs on, not a deliverable that work is part of.

### What Stage B found about this session

The session the selected method creates is a **loginwindow** session: uid 0,
off-console, with its own `loginwindow` and `UserEventAgent (LoginWindow)`
process, and **no `gui/<uid>` domain for anybody**. Creating it does not log the
executor account in, and nothing in the SkyLight surface does it either — the
`data` argument's encoding is still unknown, boot auto-login is consumed by the
console session and is not re-applied to a newly created one, and
`CGSession -switchToUserID` (the old Fast User Switching CLI) **no longer ships
on macOS 26.5** — `/System/Library/CoreServices/Menu Extras/User.menu` is gone.

So the off-console create gives a session, but not a _usable_ one. Everything
Stage B's matrix needs — `gui/<uid>`, LaunchAgents, accessibility, capture — was
measured instead against an Aqua session obtained the one way that works
headlessly: **the executor account as the console auto-login user**
(`/Library/Preferences/com.apple.loginwindow autoLoginUser` plus
`/etc/kcpassword`). Folding that into the provisioner is the open follow-up; the
Stage B test currently configures it itself.

The off-console session does persist correctly: it survives the creating process
exiting and the SSH connection closing, and `SLSReleaseSession` still reaps it
asynchronously afterwards.

### The long-lived isolated session (M3.c)

That follow-up is now closed: **the provisioner establishes the session**. The
`isolatedSession` block in `image.json` records the mechanism and step 9 of the
provisioner applies it — `autoLoginUser` in
`/Library/Preferences/com.apple.loginwindow` plus `/etc/kcpassword`, written
together because setting the name while leaving another account's password
behind makes loginwindow attempt the login, fail, and sit at the login screen
forever. A freshly built guest reports `kCGSSessionUserNameKey = agent-harbor`,
`kCGSessionLoginDoneKey = TRUE` and a live `gui/<uid>` on first boot.

Work is dispatched into that session as a **per-invocation LaunchAgent whose
`ProgramArguments[0]` is the signed bundle executable**, bootstrapped with
`launchctl bootstrap gui/<uid>`. That is not a stylistic choice: TCC attributes
a decision to the responsible process, a launchd job is its own, and wrapping
the binary in a shell script would move responsibility onto `/bin/sh` and lose
the grant silently. `/usr/local/bin/ah-isolated` is the companion runner, for
the same reason `ah-executor-doctor` exists:

```bash
ah-isolated desktop tree --app Fixture --json
```

Verified by `just computer-use-macos-isolated-session`.

### Isolated mode only runs on this image family, and `ah` enforces it

A macOS host admits exactly one Aqua session. On this image that session belongs
to `agent-harbor`; anywhere else it belongs to the person at the keyboard. So
`AH_DESKTOP_SESSION_BACKEND=macos-isolated` on an operator's own Mac would not
fail to find a session — it would find _theirs_, and drive it while reporting
that it was isolated. `macos_isolated::active()` therefore **refuses** unless the
host carries this image's provisioned-state manifest and that manifest asserts:

| Clause                                                                                                                                                                                                                                                                                                                                     | Written by                                                     | Compared against                                  |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------- | ------------------------------------------------- |
| `image.id` = this recipe's `id`                                                                                                                                                                                                                                                                                                            | step 10, from `image.json`                                     | the manifest's own claim                          |
| `image.schemaVersion`, one `ah` reads                                                                                                                                                                                                                                                                                                      | step 10, from `image.json`                                     | the manifest's own claim                          |
| `isolatedSession.mechanism` = `console-auto-login`                                                                                                                                                                                                                                                                                         | step 10; step 9 refuses to run if `image.json` names any other | the manifest's own claim                          |
| `bundle.identifier` = `dev.agentharbor.ah`                                                                                                                                                                                                                                                                                                 | step 3                                                         | **`image.json`, compiled into `ah`**              |
| the bundle at `bundle.path` verifies as that identity; its designated requirement is _exactly_ `identifier "dev.agentharbor.ah" and certificate leaf = H"<hex>"` with nothing appended; and the bundle then **satisfies** that sentence rebuilt from the compiled-in prefix plus that hex, under a second `codesign --verify --strict -R=` | step 3                                                         | **`image.json`, compiled into `ah`**              |
| `bundle.cdhash` and `bundle.designatedRequirement`                                                                                                                                                                                                                                                                                         | step 10                                                        | what `codesign` reads off the bundle on this host |

#### What that proves, exactly

The first three clauses are the manifest describing itself, and a document that
describes itself can be written by anybody. They were, until this was tightened,
the whole of the gate in practice: the bundle clause was an existence check
against a path _the manifest chose_, so ten lines of JSON and a `touch` passed
it, and on an operator's Mac that returned the operator's own running
applications out of the operator's own Aqua session.

The bundle clauses are not like that. Their expectation — the identity, and the
fact that the designated requirement names a **certificate leaf** — is compiled
into `ah` from this file, not read from the document being judged, so the
document cannot relax it.

An _ad-hoc_ signature (`codesign --sign -`, which needs no certificate, no
keychain and no privileges) is refused — and it is worth being exact about why,
because the obvious reason is not the whole one:

- Left to itself an ad-hoc signature designates `cdhash H"…"`, and `codesign`
  prints that requirement **commented out** (`# designated => …`) because it
  _derived_ it rather than reading one out of the signature. `ah` rejects the
  comment form outright; the marker is the signal, not noise to be stripped.
- But `codesign --sign -` also accepts `-r=`, and will happily **seal** a
  requirement naming a certificate leaf it has no certificate for. That one
  prints back uncommented, in exactly the shape a real signature has, so no
  amount of reading the printed requirement can tell them apart.

So `ah` does not compare the printed requirement. It requires it to be
`identifier "dev.agentharbor.ah" and certificate leaf = H"<hash>"` and nothing
further, rebuilds that sentence from the compiled-in prefix plus the hash it has
validated as hex, and asks `codesign` to **evaluate it against the code**. There
is no certificate chain behind an ad-hoc signature for that evaluation to
succeed against.

Two manifest fields are treated as hostile input rather than as data, because a
forger writes both:

- `bundle.path` is a _filename_, and macOS filenames may contain newlines.
  `codesign -d` prints `Executable=<that path>`, so a bundle staged at a path
  named `X\ndesignated => …\nY.app` used to write the forger's own requirement
  into the output `ah` was parsing. That was a working bypass on an ordinary
  workstation, with nothing but an ad-hoc signature. The path is now
  canonicalized and refused if it contains control characters, and the
  requirement is read from `codesign`'s **stdout**, which the path never
  reaches, rather than from stdout and stderr merged.
- `bundle.executable` names the program launched inside the executor's Aqua
  session. The gate vouches for the signature of the bundle _directory_, so the
  field has to be a plain relative path descending into it; `"../../../bin/sh"`
  is refused.

Passing the gate therefore means having done steps 2, 3 and 10 of the
provisioner: mint the identity, sign the bundle, stamp the manifest.

It does **not** mean the machine's own administrator could not arrange all of
that deliberately. They could — and they could equally patch the check out of
`ah`. No purely local check can do better. The property being defended is
narrower and worth stating plainly: isolated mode engages neither **by
accident** (a stray `export` in a shell profile, an environment inherited from a
CI job) nor **on the strength of an assertion** — only on a host where the
signing work was really done.

There is no boolean override, deliberately. `AH_MACOS_ISOLATED_MANIFEST` already
lets an operator point the gate at a manifest of their own, and somebody running
a hand-provisioned executor — one with the signed bundle really installed — gets
through it, because everything the gate checks is true of that host. A one-word
force flag would be strictly weaker: its only use is to engage isolated mode on
a host where those things are _not_ true, which is the accident above. An escape
hatch whose sole function is to reproduce the failure is not an escape hatch.

The check shells out to `/usr/bin/codesign`, which the provisioner already
depends on (steps 2–4 and 10). A host where `codesign` cannot run is refused
with a message that says so, rather than being reported as a failed signature.

### Build fresh. Never re-provision a guest that has already logged in

This is the one operational rule that is easy to violate and expensive to
diagnose, so it gets its own section.

On a **freshly built** guest — `build-macos-executor-image.sh --name <fresh>`,
which clones the pinned base and provisions it before the executor account has
ever reached a login window — the session comes up clean. There is no
`Setup Assistant`/`MiniBuddy` process in it, an application has a real
`AXUIElement` window, and every control the fixture's golden contract names is
reachable:

```text
AX-TRUSTED=1
AX-WINDOWS rc=0 count=1
AX role=AXApplication title=Agent Harbor Test Fixture
AX   role=AXWindow title=Agent Harbor Test Fixture
AX     role=AXStaticText value=Username … AXButton title=Login … AXStaticText value=Status: Ready
AX-RESULT OK nodes=43
```

Re-running the provisioner against a **long-lived** guest whose executor account
has already logged in once does not produce that, and cannot. Setup Assistant
suppression works by seeding the account's `com.apple.SetupAssistant.plist` from
the admin account before that account's first console login; after the first
login it is too late. `Setup Assistant -MiniBuddyYes` then owns a full-screen
`loginwindow` window at layer 2004, and from inside that session an
application's window is not vended as an accessibility element at all:

```text
AXWindows err=0 count=1
  win[0] equalsApp=1 role=AXApplication pos=<err -25205> size=<err -25205>
```

`AXWindows[0]` is `CFEqual` to the **application** element and answers
`kAXErrorAttributeUnsupported (-25205)` for position, size and subrole, so
nothing below the window is reachable. That symptom reads exactly like a broken
accessibility reader or a macOS-version regression, and it is neither — it is a
stale guest. **Delete it and build a fresh one; do not debug the reader.**

#### Exactly one reboot, and the symptom does not always come with a MiniBuddy

The provisioner contains no `reboot` and no `shutdown -r`. Console auto-login
takes effect on the **next** boot, so exactly **one** reboot belongs between
provisioning and measuring — the `sudo shutdown -r now` in [Build it](#build-it),
and no other. A guest that is rebooted a second time reaches the executor
account's _second_ post-provisioning console login, and that reproduces the same
`-25205` shape above: the M3.c contract suite came back **15 passed / 2 failed**,
the screenshot suite **19/2/4**, and none of the fixture's golden controls were
present anywhere in a 7738-node tree.

In that case **no `Setup Assistant` process is running at all**, so do not
diagnose by looking for one. The failure shape means "this is not the executor
account's first post-provisioning console login", which a stale guest and an
extra reboot both produce; the remedy is the same for both. The suite's own
diagnostic says this, having previously misattributed it to Setup Assistant.

And the second boot may not be one you performed. A guest was reported to have
**auto-rebooted about six minutes into first boot** with nothing having asked it
to, dropping a suite that was already running into the second login window
mid-run. So treat "still in the first login window" as something to **check**
before trusting a measurement, not just a rule to follow: a run that spans a
reboot reports failures that look like reader bugs and are not.

##### Check it with the login count, not with `last reboot`

`last reboot` on a healthy guest shows **more than one** `reboot time` entry, and
that is not a symptom — the most recent two are the clone's own first boot
(console user `admin`) followed by the one reboot [Build it](#build-it) tells you
to perform. Reading those lines as "it rebooted itself" is how the report above
was arrived at, and a guest built afterwards to reproduce the fault held a
single boot session for 45 minutes under 30-second polling without ever doing it.

**The absolute count is not 2 and must not be asserted as 2.** `wtmp` is part of
the disk image, so the base image's own build history is inside it. Measured on
the pinned base (`macos-tart-runner:tahoe-nix-v1`), `last` reports
`wtmp begins Thu Jun 4 05:06:42 UTC 2026` and **five** inherited `reboot time`
entries from June and July. A freshly provisioned guest therefore reads **6**,
and **7** after the one documented reboot. Only the _delta_ across a reboot, or
the executor account's console-login count, means anything:

```bash
# The inherited entries move this number; the delta across one reboot is 1.
sshpass -p admin ssh admin@"$(tart ip ah-macos-executor)" "last reboot | grep -c '^reboot'"
```

Two things do discriminate, and both are cheap:

```bash
# Exactly one still-logged-in line means the first login window is still open.
sshpass -p admin ssh admin@"$(tart ip ah-macos-executor)" last agent-harbor

# Stable across the whole run means no reboot happened during it.
sshpass -p admin ssh admin@"$(tart ip ah-macos-executor)" sysctl -n kern.bootsessionuuid
```

Use `kern.bootsessionuuid`, not `kern.boottime`. `bootsessionuuid` names the boot
itself; `boottime` is a wall-clock instant, so a clock step rewrites it with no
reboot behind it and a `boottime`-keyed watcher calls that step a reboot. Such a
step, of a second or two early in boot, was hit while chasing this — but do not
rely on seeing it either: a later guest polled at 1 Hz from seven seconds into
boot held `boottime` constant to the microsecond across two separate boots. The
point is that `bootsessionuuid` needs no such caveat.

One mechanism on this image really can restart it unattended and is worth knowing
about even though it was not caught doing so: **automatic software update is on
in the base image** (`AutomaticDownload = 1`, `com.apple.commerce AutoUpdate = 1`,
`softwareupdate --schedule` on). Within a minute of every boot it scans, offers
newer macOS builds, and runs `SoftwareUpdateNotificationManager` _inside the
executor account's Aqua session_. `AutomaticallyInstallMacOSUpdates` is unset, so
macOS downloads but asks before installing, which is why this is listed as
capable rather than guilty — and why quiescing it in the provisioner is the first
thing to try if the symptom ever recurs.

Two related notes, both measured while chasing this:

- The `DidSee*` keys are not the gate. The admin account has seven of them still
  `0` and gets no MiniBuddy, while an account with thirty-two set to `TRUE` can
  still get it. Seeding the whole plist from an account that has demonstrably
  completed setup is exact by construction and does not drift when Apple adds a
  pane, which is why the provisioner does that instead.
- Do **not** try to kill Setup Assistant when you do meet it. It is part of the
  login, and `pkill` on it logs the session out (`kCGSessionIsLoggingOutKey`
  turns `TRUE` and `gui/<uid>` disappears).

## Verified on

macOS 26.5, build 25F71, arm64, SIP disabled — the pinned base
`ghcr.io/metacraft-labs/macos-tart-runner:tahoe-nix-v1`. A different macOS build
may move the TCC schema or the attribution rules; the test fails loudly rather
than skipping when it does.
