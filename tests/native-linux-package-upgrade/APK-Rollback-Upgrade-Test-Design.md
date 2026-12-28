<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words scriptlet scriptlets SHLVL
-->

# APK Rollback Upgrade Test Design

## Scope

This proof is the APK/apk package-manager rollback slice for installed-version
activation. It builds real `agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` APK
packages for versions N and N+1 with the production nFPM manifests, production
post-install and pre-remove package lifecycle hooks, the production stable
launcher, and real portable Nix binaries.

The guest runs in an Alpine Docker container. It installs version N and
attempts the faulted N+1 upgrade with `apk add --allow-untrusted`, so the
initial install and upgrade use Alpine's package manager and the nFPM-generated
APK scriptlets.

There are two APK rollback targets:

- `just test-native-linux-apk-rollback-upgrade` uses a live
  runner of an unsupported protocol version and writes
  `target/test-logs/native-linux-apk-rollback-upgrade/<run-id>/`.
- `just test-native-linux-apk-post-takeover-rollback-upgrade` uses a real
  activation-store publication failure after successor takeover and writes
  `target/test-logs/native-linux-apk-post-takeover-rollback-upgrade/<run-id>/`.

## APK Scriptlet Environment

The rollback proof does not use `AH_DAEMON_UPGRADE_FAULT=before-adoption` as
the effective fault trigger under APK. A real `apk add --allow-untrusted`
environment probe in the driver installs a tiny APK whose post-install script
records its environment (variable names, and values only for the fault
variables, as [Daemon-Hot-Upgrade-Integration-Test-Design.md](../../specs/Daemon-Hot-Upgrade-Integration-Test-Design.md#evidence-model) requires). On Alpine 3.20 / apk-tools 2.14, the scriptlet sees a
sanitized environment containing only the basic execution variables such as
`PATH`, `PWD`, and `SHLVL`; `AH_DAEMON_UPGRADE_FAULT` is absent even when it is
set on the `apk add` command line. The probe also sets
`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication` and records
that APK strips it from the scriptlet environment too.

That behavior also affects test-only hook overrides such as
`AH_NFPM_DAEMON_PID_FILE`. The Agent Harbor APK proof therefore starts the test
daemon with the normal root daemon PID file location used by the production
activation hook, allowing the post-upgrade activation command to discover the
live daemon without relying on sanitized-away environment variables.

The production post-install hook also bootstraps a minimal process environment
when the package manager omits it: `HOME`, `USER`, `LOGNAME`, and
`XDG_STATE_HOME` are derived from the script's effective user before the hook
invokes `ah daemon activate-installed-version`. This is required for real APK
daemon handoff because the successor daemon can touch normal user/state path
helpers while starting under the package scriptlet.

The evidence directory records:

- `apk-env-probe.status`
- `apk-scriptlet-env-probe.env`
- `apk-scriptlet-env-probe.fault`
- `apk-env-probe.stdout.log`
- `apk-env-probe.stderr.log`

## Fault Modes

`AH_APK_ROLLBACK_UPGRADE_FAULT_MODE` selects the fault mode. It defaults to
`unsupported-runner-protocol`, which fails the upgrade before the successor
takes over.

### Unsupported Runner Protocol

Because APK strips `AH_DAEMON_UPGRADE_FAULT`, the default proof uses a
production-realistic fault instead of a test-only environment fault. The guest
starts a real packaged N `ah agent record` runner that declares runner protocol
version 0, below the oldest version a daemon accepts. The N daemon refuses its
registration without ending it, and the runner's live reference stays in the
activation store while it lives.

The guest also kills a second N runner with `SIGKILL`, which leaves its
reference behind. That reference is not a fault: a reference whose process is
gone does not block a hand-over (`specs/Live-Upgrades.md`, "Stale runner
references"). It is there to check two rules of that section: a refused
hand-over leaves the store as it found it, and a successful one removes the
dead runner's reference.

The N+1 APK upgrade then runs:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption apk add --allow-untrusted ...
```

The environment variable is intentionally recorded as stripped by APK. The
actual failure route is the live runner: the N+1 package post-upgrade script
invokes the production `ah daemon activate-installed-version` command, and the
successor daemon validates the runner live references before it asks the old
daemon to drain. It exits with "declares unsupported protocol version 0" before
taking over the daemon PID file. The package scriptlet fails and `apk add`
exits nonzero. The proof requires that message, with the runner's reference id,
in the hand-over record, the successor's log or apk's output, so an upgrade
that fails for another reason does not pass.

This is still a package-manager proof: the N+1 activation is reached only
through the real APK post-upgrade script from the real N+1 package. The proof
does not modify packaged binaries, does not add a test-only package-script
backdoor, and does not invoke the package script directly.

### Post-Takeover Publication Failure

`just test-native-linux-apk-post-takeover-rollback-upgrade` sets
`AH_APK_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication`.
Because APK strips `AH_DAEMON_ACTIVATION_FAULT`, this mode does not depend on
an environment fault. After version N is installed and a real N daemon plus a
long-running N runner are live, the guest leaves `current.json` valid and
pointing at N, removes the activation-store `current` symlink, and creates a
directory at the same `current` pointer path.

The N+1 APK upgrade then runs only through:

```text
apk add --allow-untrusted ...
```

The N+1 package post-upgrade script invokes the production
`ah daemon activate-installed-version --storage-mode managed` command. The
successor N+1 daemon takes over first. Publication then fails in the activation
store's production current-pointer path because replacing the `current`
directory with the temporary symlink fails. The activation command rolls the
daemon back to a new N daemon process, leaves `current.json` on N, reports the
post-takeover publication failure, and exits nonzero through the APK scriptlet.

## APK Failure Semantics

The proof records APK's actual scriptlet-failure semantics. On Alpine 3.20,
when an N to N+1 post-upgrade script fails, `apk add --allow-untrusted` exits
nonzero and the APK database records both upgraded packages at N+1. Agent
Harbor activation state is separate. In unsupported-runner mode, `current.json`,
the daemon PID file, and new stable-launcher invocations remain on N because
the successor never takes over and the activation command never publishes N+1
current metadata. In post-takeover mode, the successor does take over,
publication fails before `current.json` is rewritten, and the activation command
rolls back to a new N daemon process.

The proof asserts both layers explicitly:

- APK command exit status is nonzero.
- APK package database records `agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` at
  N+1 after the failed scriptlet.
- Activation-store current metadata remains on N.
- The unsupported-runner mode keeps the old daemon PID and executable on N.
- The post-takeover mode restores the daemon PID file to a new live N daemon
  process whose executable is under `/var/lib/agent-harbor/versions/N`.
- The old live runner remains on N.
- A new post-failure `/usr/bin/ah agent record` runner still resolves to N.

## Repair Path

After the fault is observed, the test clears only the induced fault. In
unsupported-runner mode it ends the runner that blocks the upgrade, and the
runner removes its own reference; the test never edits the store. In post-takeover mode it removes only the `current` directory
publication fault, leaving `current.json` untouched and still pointing at N. It
then builds a local APK repository from the same N+1 package files and retries
through APK:

```text
apk index --output <repair-repo>/APKINDEX.tar.gz <repair-repo>/*.apk
apk fix --allow-untrusted --repository <repair-repo> --reinstall agent-harbor
```

This repair is intentionally a package-manager retry rather than a direct script
invocation. APK records the N+1 package version even when the post-upgrade
scriptlet fails, so re-adding the same local N+1 APK files is a no-op and does
not rerun the scriptlet. `apk fix --reinstall` is apk-tools' package repair
operation; pointing it at a local repository containing the exact N+1 APK files
gives apk a package source for the installed N+1 `agent-harbor` package and
causes apk to reinstall that package and rerun its N+1 post-upgrade scriptlet
after the induced fault has been cleared.

## Assertions

The proof records and verifies:

- Version N installs through `apk add --allow-untrusted` and publishes current
  metadata for N.
- A real packaged daemon runs from N.
- A long-running real packaged `ah agent record` runner runs from N.
- APK strips `AH_DAEMON_UPGRADE_FAULT` from maintainer scripts.
- APK strips `AH_DAEMON_ACTIVATION_FAULT` from maintainer scripts.
- A live N runner that declares an unsupported protocol version makes the N+1
  APK post-upgrade activation fail before daemon takeover, with a message that
  names its reference. The runner is not ended.
- A killed N runner's reference is kept by that refused activation and removed
  by the repaired one.
- In post-takeover mode, the induced `current` directory makes the production
  activation-store current-pointer publication fail after successor daemon
  takeover, activation logs mention the post-takeover failure and daemon
  rollback success, and the daemon PID file names a new live N daemon process.
- After the failed upgrade, current metadata still points at N, the daemon PID
  remains on N, the old N runner is still live, and a new `/usr/bin/ah` runner
  still resolves to N.
- `apk fix --reinstall` against a local N+1 repair repository reruns the N+1
  package scriptlet after the induced fault is cleared.
- Current metadata advances to N+1 and daemon handoff occurs after repair.
- After installing N and after repair, the `current` pointer, read with
  `readlink`, is a symlink to the installed-version root that `current.json`
  names. In post-takeover mode this shows that repair replaced the injected
  directory with the N+1 pointer.
- Old N runners survive the repair; new runners launched after repair use N+1.
- Managed cleanup refuses N while old N runners are live and removes N after
  those runners exit.

## Evidence Layout

Every run writes a unique directory:

```text
target/test-logs/native-linux-apk-rollback-upgrade/<run-id>/
target/test-logs/native-linux-apk-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes package build logs, expanded nFPM configs, APK command
logs, the scriptlet environment probe, the faulted APK exit status, package
database snapshots before install, after install, after fault, and after
repair, current metadata snapshots before failure, after failure, and after
repair, `readlink` captures of the `current` pointer after install and after
repair, daemon PID snapshots, runner manifests, `/proc/<pid>/exe` captures,
the unsupported and the killed runner's live-reference evidence, repair repository index and
`apk fix --reinstall` logs, live-reference snapshots, cleanup refusal/success
logs, and `assertions.json` naming the rollback facts. Post-takeover runs also
record the `current` directory fault path, the pre-fault `current.json`, the
fault-clearing evidence, and `/proc/<pid>/exe` captures for the restored N
daemon and repaired N+1 daemon.

## Non-Goals

This proof is intentionally limited to APK packages installed and repaired
with apk inside an Alpine Docker guest. It does not prove that
`AH_DAEMON_UPGRADE_FAULT=before-adoption` can reach APK maintainer scripts; the
evidence demonstrates the opposite on the tested Alpine/apk version. It does
not claim DEB/apt, RPM/dnf, Pacman, AI-tools post-takeover rollback, AppImage
auto-update, portable tarball rollback, Incus or VM restore behavior, macOS,
Windows, real-adapter package-manager sessions, release-gate coverage for
post-takeover publication failure, or full release-gate coverage.

## The Package Set

Since BPP-M2p (`specs/Packaging.md` § Package Hierarchy, PKG-AREQ10) the
package that carries `ah` and its activation is `agent-harbor`, which depends
on `agent-harbor-fs` and `agent-harbor-ai-tools` of its own version; the
retired CLI-only package this proof installed before is no longer built. The
runner expands each production nFPM config with `nfpm-package-set.py`. The
`ah`, snapshot daemon, AgentHarborFS and proxy binaries are the real portable
builds. Every other payload is a stand-in: Appium, `oq`, the AI tools (unless
this proof stages its own versioned AI-tools payloads), and a stub Electron app
that nothing in the guest starts. Every dependency on a distribution package
except `tmux` and `fuse3` is left out, so the guest needs nothing the prepared
base images do not carry. The Electron libraries and the desktop stack are
checked by `tests/nfpm_package_relations_test.py` and the release's repository
installs, not here.
