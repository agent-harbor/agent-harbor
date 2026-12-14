# Installing and Upgrading Agent Harbor

This guide explains how Agent Harbor installs and upgrades without interrupting
running work, and where the guarantee does and does not apply.

## Installed-Version Activation Model

Agent Harbor upgrades select a new installed version for new daemon starts and
new sessions. Existing `ah agent record` runners keep using the installed
version they started with until they exit.

In practice, an upgrade changes the activation store current pointer or the
stable launcher target. It does not rewrite files that an already-running
daemon, runner, mount helper, or packaged tool is executing. Cleanup is a
separate operation and waits until live references drain.

Package hooks use the package-manager-neutral command
`ah daemon activate-installed-version` after the new installed-version
directory is complete. That command validates the new version, performs daemon
handoff when a daemon is live, and publishes the new current pointer for future
invocations.

## Nix and Home Manager

For a flake-based Home Manager setup, upgrade through the normal Nix workflow:

```bash
nix flake update
home-manager switch
```

If your configuration follows a source checkout input instead of a registry or
GitHub input, update that checkout or input revision first, then run
`home-manager switch`.

The Home Manager activation script and Nix package wrapper perform the
Nix-specific work around the generic activation command:

- Package hooks run generic `ah daemon activate-installed-version`.
- Daemon and runner GC roots/pins are package/module responsibilities.
- There is no special `ah daemon nix-*` command.

Nix store paths are external immutable installed versions. New shells and new
sessions use the version selected by the profile or activation store. Existing
`ah agent record` runners continue from their old Nix store path until they
exit, with wrapper-created pins keeping that path available when possible.

### Run at startup, and the renamed startup service

The Home Manager, NixOS and nix-darwin modules install the per-user startup
service under the same name the `ah` CLI uses: the systemd user unit
`agent-harbor-daemon.service` (Home Manager and NixOS) and the LaunchAgent
`com.agent-harbor.daemon` (nix-darwin). Earlier releases installed
`agent-harbor.service` and `org.nixos.agent-harbor` instead.

Installing the service no longer decides whether the daemon runs at login.
The service starts the daemon only when your **run at startup** setting is on:

```bash
ah server autostart enable    # start Agent Harbor when you log in
ah server autostart disable   # keep the service installed, start nothing
ah server autostart status    # the setting, the registration, its last run
```

The setting is `daemon.autostart` in your configuration file. Onboarding asks
about it; signing in with `ah login` does not change it.

What changes on the first switch to this release:

- The switch removes the old unit or LaunchAgent, and the supervisor may stop
  the daemon it started (Home Manager stops units that leave the
  configuration, and nix-darwin unloads removed LaunchAgents). Agents already
  running in sessions keep running, and the next `ah` command starts a daemon
  on demand.
- If you never turned run at startup on (the setting is unset), the new
  service starts nothing at your next login. Nothing enrolls this computer
  with your fleet until you run an `ah` command or the app. Run
  `ah server autostart enable` once to have the daemon start at login, as the
  old unit did.
- A unit you registered yourself with `ah server autostart enable`, at
  `~/.config/systemd/user/agent-harbor-daemon.service`, is replaced by the
  Home Manager one on the next `home-manager switch`. The module takes over
  that path instead of stopping with a "file is in the way" error.

The activation scripts never turn run at startup on for you. It is your
choice, and the module leaves it to you.

## Native Linux Packages

Agent Harbor is one package, `agent-harbor`, in every Linux format. It carries
the CLI core and the desktop app, and installs its two components,
`agent-harbor-fs` and `agent-harbor-ai-tools`, at its own version. The CLI-only
`agent-harbor-cli` of v0.6.17 and earlier is retired; a development machine
that still has it, or an `agent-harbor` from before the change, removes it by
hand first ([Migration Guide](./Migration-Guide-Lightweight-Packages.md)). A host without
a display can leave out the recommended desktop stack
(`apt install --no-install-recommends agent-harbor`).

On Debian and Fedora the recommended packages include the distribution's
Chromium, which `--browser chromium` drives. On Ubuntu they do not: Ubuntu's
`chromium` package only installs the Chromium snap (and `snapd`), so the
package leaves it out. Install a Chromium yourself on Ubuntu if you want
`--browser chromium`; without it the bundled Electron app is the browser.

Native Linux packages use the ordinary package-manager upgrade path, such as
`apt upgrade`, `dnf upgrade`, `apk upgrade`, or `pacman -Syu`.

The package-manager upgrade installs the new package files, then activation
hooks run `ah daemon activate-installed-version`. Old runners continue from
the installed version they already opened. New daemons and new sessions use the
activated version. Cleanup of old managed versions is deferred until live
references drain.

## Portable Tarball

Portable tarball installs need side-by-side roots plus a stable
launcher/current pointer:

- Extract each version into its own directory.
- Point the stable launcher/current pointer at the new version during upgrade.
- Leave old roots in place while old daemon or runner processes reference them.

Overwriting a live extracted directory voids the uninterrupted upgrade
guarantee. Use a new side-by-side root for each version instead.

## The Desktop App's AppImage

The desktop app's AppImage is not an installed-version channel. Each version
is a new file, and Agent Harbor does not hot-upgrade from one image to the
next: quit the app before you start the new image. Until 2026-11-18 this guide
also described a CLI AppImage with side-by-side roots. No release ever shipped
that, and the channel is retired. Use the portable tarball for the CLI without
a package manager.

## Homebrew, macOS, and Windows

The intended model for Homebrew, macOS app or cask installs, and Windows
MSI installs is the same side-by-side/stable launcher behavior:

- Stage each version into a versioned payload location.
- Keep stable launchers or service definitions pointing at the current version.
- Leave older payloads available while live references point at them.

Package-family release evidence is required before claiming production smooth
upgrade for Homebrew, macOS, or Windows channels. Until those package-family
gates are green, treat this section as the intended behavior, not a completed
production guarantee for those channels.

## macOS App from the Nix Flake

A Nix-managed Mac can take `Agent Harbor.app` from the same pinned flake
revision as its `ah`, instead of from a DMG. The flake is in the
`agent-harbor/agent-harbor` repository, which is internal, so these commands
work only for members of the organisation. Build it and copy it into
`/Applications`:

```bash
nix build github:agent-harbor/agent-harbor/<rev>#agent-harbor-macos-app --out-link /tmp/agent-harbor-app
sudo rm -rf "/Applications/Agent Harbor.app"
sudo ditto "/tmp/agent-harbor-app/Applications/Agent Harbor.app" "/Applications/Agent Harbor.app"
```

To upgrade, repeat the commands with the new revision, but first stop every
process that runs from the bundle. Quitting the app is not enough. The app
starts the per-user daemon (`ah server start`, which owns `acp.sock` and the
daemon's other sockets) from `Contents/Resources/cli/ah` as a detached
process. By design that daemon outlives the GUI: every `ah` client shares
it, and it exits by itself only after 24 hours without activity (its
default idle timeout). See
[Auto-Daemonization](../specs/Auto-Daemonization.md). Before you replace the
bundle:

1. Let the sessions that the bundled `ah` runs finish, or stop them with
   `ah session stop <id>` (`ah session list` shows them).
2. Quit the app, so that it does not start the daemon again.
3. Stop the daemon. `ah server status` prints its `pid=`. `kill <pid>` sends
   SIGTERM, and the daemon shuts down gracefully. Do not run other `ah`
   commands after this step, because a command that needs the daemon starts
   a new one.
4. If you let the app install its privileged sandbox LaunchDaemon, it runs
   from a copy under
   `/Library/Application Support/Agent Harbor/privileged/`, not from the
   bundle, so the copy below does not disturb it. After the copy, run
   `sudo "/Applications/Agent Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon" install`
   to restart it on the new version.
5. Wait until
   `pgrep -fl "/Applications/Agent Harbor.app/Contents/"` prints nothing.
   Only then run the `rm -rf` and `ditto` commands above.

Like the DMG, this bundle is meant to be only the package source for the
activation model above. On macOS that model is still the intended behavior
(see the previous section): today the app runs `ah` straight from
`Contents/Resources/cli/`, so replacing the bundle under a running `ah` is not
covered by the uninterrupted-upgrade guarantee.

This build is ad-hoc signed. It does not contain the FSKit extension, the
background-process login item or the bundled AI agents. A nix-darwin
activation snippet that keeps `/Applications` in step with the pin is in
[Packaging § Nix-Built macOS App](../specs/Packaging.md#nix-built-macos-app),
which also explains these limits and how to add Developer ID signing and
notarization.

### Using the flake `ah` with the flake app

Install the standalone CLI from the **same revision** as the app, so the app's
daemon accepts it:

```bash
rev=<revision>
nix profile install "github:agent-harbor/agent-harbor/$rev#ah"
nix build "github:agent-harbor/agent-harbor/$rev#agent-harbor-macos-app" --out-link /tmp/agent-harbor-app
sudo rm -rf "/Applications/Agent Harbor.app"
sudo ditto "/tmp/agent-harbor-app/Applications/Agent Harbor.app" "/Applications/Agent Harbor.app"
```

On nix-darwin, put `packages.aarch64-darwin.ah` in
`environment.systemPackages` and copy the app with the activation snippet
linked above, both from the same flake input.

Both are ad-hoc signed, without a team identity to compare. The app therefore
records, when it is built, the exact store path and code hash (cdhash) of the
standalone `ah` of its revision in
`Contents/Resources/cli/same-build-cli`. The daemon started from the app
accepts its own executable and that one recorded CLI; it refuses any other
binary, including an `ah` from another revision or a copy at another path.
Commands such as `ah credentials status` that ask the daemon for a credential
then work from the `ah` on `PATH`. If they fail with "this unsigned build
accepts only its own executable and its same-build CLI", the app and the CLI
come from different revisions; move both to the same one.

The trust goes one way. If the daemon is the standalone `ah` instead (for
example a nix-darwin service), it accepts only itself, and the app's bundled
CLI is refused credentials. The design and its alternatives are in
[Packaging § Same-build CLI](../specs/Packaging.md#same-build-cli).

## Cleanup and Forced Uninstall

Normal cleanup refuses live references. It may remove old managed versions only
when they are non-current and no live daemon, runner, mount helper, mapped
shim, voice runtime, or package-owned reference still points at them.

Final package uninstall removes package-owned launchers, services, metadata,
and files according to that package manager's normal rules, while preserving
referenced Agent Harbor activation payloads when needed.

Forced destructive uninstall is explicit. It may terminate daemons, sessions,
mounts, helpers, or packaged tools, and it may remove activation metadata or
payloads that normal cleanup would keep. Use forced uninstall only when ending
running Agent Harbor work is acceptable.

## Troubleshooting Upgrades

When an upgrade does not behave as expected, inspect the concepts rather than
trying package-family-specific daemon commands:

- Activation store/current pointer: which version new invocations should use.
- Live references: which daemon, runner, mount, shim, or voice processes still
  keep an old version alive.
- Upgrade events: whether activation requested, handoff, commit, rollback, or
  failure events were emitted.
- `ah daemon cleanup-installed-version`: whether cleanup reports live blockers
  or says an external immutable root belongs to the package manager.

Do not delete old roots just because a package-manager upgrade completed. First
confirm that the old installed version is not current and has no live
references.
