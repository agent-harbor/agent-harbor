# Threat audit tm-ah-desktop: Electron main process, IPC, deep links and the updater (2026-12-10)

<!-- cspell:ignore neutralised confirmers msiexec -->

Session `tm-ah-desktop`, code reading only. Nothing was built,
run or probed.

## Tips

- agent-harbor `agents` read at **03a320114c**
  (`03a320114c304f329c827d5f817bef74ae42770a`, 2026-12-10 23:48 +0200). The
  brief named 455b516656, which `agents` had moved past by the time the clone
  was made.
- Re-checked before filing against `agents` at **438d06f7ab**. None of the
  cited files changed, and no issue added in between covers these defects.

## Method

- Discovery used two sub-agents. One read the updater, install and
  packaging code. The other read renderer-to-main IPC.
- I read the deep-link path myself.
- Every filed finding was re-read at the tip by a separate confirmer.
  The confirmer had to agree on three things: the defect, that a listed actor
  can reach it, and the severity.
- Candidates the confirmers downgraded to low and latent went to the
  deferred list, with one exception.
- Duplicates were checked with `rg` over `issues/` at the tip and with
  `audit-claim check` for each candidate. Every filed item was claimed and
  then updated with its file.

## Surfaces read

At 03a320114c. Files are read in full unless marked "parts".

- **Main process** (`electron-app/src/main/`):
  - Read in full: `index.ts`, `protocol-handler.ts`, `deep-link-navigation.ts`,
    `external-links.ts`, `open-in-editor.ts`, `tui-delivery.ts`,
    `notifications.ts`,
    `windows-updater.ts`, `daemon-installer.ts`, `cli-symlink.ts`,
    `daemon-binary.ts`, `fskit-extension.ts`, `background-process.ts`,
    `background-process-status.ts`, `config.ts`, `menu.ts`,
    `inbox-notifications.ts`, `tray-activity.ts`.
  - Read in parts: `session-intent*.ts`, `intent-resolver.ts`, `tray*.ts`,
    `account-limits-notifications.ts`, `attention.ts`, `window-controls.ts`.
  - Read in full: `health/`.
  - `automation-rpc.ts` and `automation-stdio.ts`, read only for
    reachability. They speak stdio to an `ah` parent and are not reachable
    from a window.
- **Preloads**: `electron-app/src/renderer/health/preload.ts`.
- **Packaging**:
  - In `electron-app/`: `electron-builder.yml`, `package.json`,
    `build-resources/` (`afterPack.cjs`, `flip-fuses.cjs`,
    `fuses.config.cjs`, `customSign.cjs`, `msiProject.cjs`, entitlements,
    `linux-dispatcher.sh`).
  - Elsewhere: `packaging/nfpm/`.
  - Read with `git show`: `nix/macos-app.nix`, `scripts/assemble-macos-app.py`,
    `scripts/fleet_sign_macos.py`, `scripts/check-macos-claude-code-acp.sh`,
    `.github/workflows/{release,fleet-pin-sign-macos}.yml`.
- **Windows updater (`git show`)**: `crates/ah-windows-updater/` (feed, http,
  sums, decision, verdict, files, acl, launch, `msiexec`, trust, constants).
- Sweep from the brief:
  `rg -n "ipcMain\.(handle|on)|contextBridge|openExternal|openPath|setAsDefaultProtocolClient|open-url|second-instance|nodeIntegration|contextIsolation|sandbox:|webSecurity|will-navigate|setWindowOpenHandler|autoUpdater|feedURL|child_process|spawn\(|exec\(" electron-app/src`.

## Model and spec sections checked

`docs/Security-Review-Threat-Model.md` covers login, vault and review
environments. It has no desktop-app section. The desktop app's controls are
stated in the specs below, and those were checked:

- `specs/Handling-AH-URL-Scheme.md`:
  - URL shapes; Delivery in the Electron app (AL46); URL forms and
    validation; Security of surface links.
  - Opening the session's workspace in an editor (AUL-AREQ3, E-3); Create
    flow confirmation; Security and hand-off.
- `specs/Agent-Harbor-GUI.md`: DAPP-AREQ3; the AppImage design D.
- `specs/Agent-Harbor-Electron.md`: release integration, fuses, AHE-AREQ2.
- `specs/Packaging.md`: PKG-AREQ9/11, the fuse check, Code Signing, and the
  Windows updater sections.
- `specs/Sensitive-Store-Key-Custody.md` (fuses).

## Findings filed

All four were reported to audit-mgr on confirmation.

| ID  | Issue                                      |
| --- | ------------------------------------------ |
| D1  | a security record held until its fix lands |
| D2  | a security record held until its fix lands |
| D3  | a security record held until its fix lands |
| D4  | a security record held until its fix lands |

## Deferred (ranked)

Not filed. Either the confirmer downgraded it to low or latent, or it is
mostly tracked already, or it needs verification outside this scope.

1. **The macOS fleet bundle is built without fuses, and its gate requires
   `RunAsNode` on.** Low, latent: the fleet signing workflow has never run.
   - No fuse step in `nix/macos-app.nix:396-449@03a320114c`. The app is
     unpacked and `ElectronAsarIntegrity` stripped
     (`scripts/assemble-macos-app.py:21-22,419-422`).
   - The fleet job signs that bundle with the Developer ID
     (`scripts/fleet_sign_macos.py:648-651`). It then gates on
     `scripts/check-macos-claude-code-acp.sh:141-147`, which dies if
     `RunAsNode` is off. The product needs `RunAsNode` on until `ah-node`
     (AHE-AREQ2) exists.
   - Already tracked as not implemented by PKG-AREQ11
     (`specs/Packaging.md:946-962`), and in
     `issues/2026-11-24-the-signed-macos-apps-bundled-claude-code-acp-is-killed-with-sigkill-when-the-release-check-starts-it.org:100`.
   - New and worth a spec fix:
     - `specs/Packaging.md:2727-2729` says the check verifies `RunAsNode` is
       off, the inverse of the script.
     - `specs/Agent-Harbor-Electron.md:164-169` assumes the fleet job flips
       fuses through electron-builder, which it never runs.
     - That issue's line 125 says the fleet verification will fail. It
       passes (fails open).
2. **The AppImage desktop entry always passes `--no-sandbox`**
   (`electron-app/electron-builder.yml:663-672@03a320114c`). Low.
   - The spec chose it deliberately (`specs/Agent-Harbor-GUI.md:2058-2066`).
   - It affects only integrated desktop entries. AppRun adds the flag anyway
     where user namespaces are restricted.
   - The .deb and .rpm are sandboxed, and the fleet uses Nix.
   - A renderer exploit is still needed.
   - Related: the automation host's `--no-sandbox` when nested
     (`crates/ah-cli/src/display_session.rs:413-443`) and
     `issues/2026-11-16-the-voice-browser-runs-provider-pages-without-chromiums-sandbox-…`.
3. **Window session hardening**: HELD, fix pending. <!-- 4b: neutralised -->
4. **An "Open IDE" deep link opens Remote-SSH on a host taken from the
   session record, with no confirmation.** Low.
   - Code: `electron-app/src/main/open-in-editor.ts:101-166,303-305@03a320114c`.
   - The link cannot choose the host. A hub- or executor-supplied
     `workspace.host` can, and any web page can fire the link. The SSH client
     then authenticates to that host with the user's keys (Remote-SSH
     installs its server there).
   - The spec's open choice E-3 (`specs/Handling-AH-URL-Scheme.md:831`)
     already weighs a confirmation for remote destinations. The actor
     needs a compromised fleet member.
5. **The Windows updater has no revocation check, no `SHA256SUMS` freshness
   (a mirror can freeze updates), and no download-size bound without
   `Content-Length`.** Low.
   - Code: `crates/ah-windows-updater/src/{trust.rs:119,sums.rs,win/http.rs}`.
   - Today it fails closed: the identity EKU constant is empty, and nothing
     is published under `windows/`.
   - The rest checked sound: fixed HTTPS origin, TLS 1.2+, same-origin
     redirects, SHA-256 plus Authenticode plus publisher and EKU plus
     timestamp, no downgrade, a locked file handle until `msiexec` exits, a
     private ACL'd directory, and a verified helper copy.
6. **A per-machine MSI in a custom directory puts `resources\cli` on the
   machine `PATH` with no ACL lock.** Low, non-default.
   - Code: `electron-app/build-resources/msiProject.cjs:197-213`.
7. **The legacy macOS `osascript … with administrator privileges`
   installers run a user-writable bundle binary as root, and quote
   incorrectly.** Latent, because the code is dead.
   - Code: `electron-app/src/main/daemon-installer.ts:270-283`,
     `cli-symlink.ts:210-220`. Commented out at `index.ts:1520-1533`.
   - `issues/2026-12-10-the-desktop-wizards-system-setup-step-cannot-install-the-snapshot-daemon-or-the-cli-symlink.org`
     proposes the osascript flow, which would bring these flaws back to
     life. Its fix should verify the binary's signature and owner first.
8. **Environment override**: HELD, fix pending. <!-- 4b: neutralised -->
9. **Notification text**: HELD, fix pending. <!-- 4b: neutralised -->
10. **The `st` share token of a shared link is logged by the main process
    and passed in `ah tui open --st <token>` argv.** Low.
    - Code: `electron-app/src/main/index.ts:187,214,871`, `tui-delivery.ts`.
    - The spec says `st` is an opaque, revocable handle and not a secret
      (`specs/Handling-AH-URL-Scheme.md:220-224`).
11. **Daemon onboarding routes**: HELD, fix pending. <!-- 4b: neutralised -->
12. **Stale updater configuration (informational).**
    - `publish: github` "for auto-updater" (`electron-builder.yml:343-348,682-686`),
      and `specs/Agent-Harbor-GUI.md:2519` "Electron's auto-updater".
    - Nothing uses `electron-updater`.

**Item filed by another audit**: HELD, fix pending. <!-- 4b: neutralised -->

## Checked and sound

- **Deep-link parsing** (`protocol-handler.ts`):
  - Strict allow-lists for ids, feedback ids and portal pages.
  - Refuses ports, credentials, dot segments, backslashes and control
    characters; `create` is refused.
  - Routes are built only from validated parts and loaded only on the app's
    own WebUI origin (`deep-link-navigation.ts:64-70,102-127`).
  - The editor link ignores host and folder parameters from the link.
  - TUI delivery uses an argument vector (`tui-delivery.ts`, `runAh`
    through `execFile`).
- **Session intents from OS links** ask through a native dialog that
  defaults to Cancel, built from validated parts only.
- **`second-instance` and `open-url`**: the single-instance lock is per
  user. Only the first `agent-harbor://` argument is used.
- **`openExternal`**: `window.open` passes http(s) only and rejects
  credentials in the URL. Every other site uses a constant URL or a validated
  editor URL.
- **Windows**: `webPreferences` on the main, wizard and health windows have
  `contextIsolation` on and `nodeIntegration` off, with Electron's default
  sandbox.
- **Packaging**: on the electron-builder path the fuses are flipped before
  signing on every platform, and an unknown fuse fails the build. Windows
  signing uses SHA-256 only, behind a gate on release tags.
- **`ah webui --gui-token`**: the token travels over a stdout pipe and is
  never logged.

## Could not check

- Anything at runtime.
- **Runtime behaviour**: HELD, fix pending. <!-- 4b: neutralised -->
- **Route coverage**: HELD, fix pending. <!-- 4b: neutralised -->
- **Notification rendering**: HELD, fix pending. <!-- 4b: neutralised -->
- `install.ps1` parity with the updater. The AppImage runtime's C source.
  macOS `sudo` and `HOME` for `ah-macos-launcher.sh`.
- The routed numbers in the brief (#7 … #425) could not be mapped to issue
  files, which are named by date. Duplicates were checked by symptom with
  `rg` over `issues/` and with `audit-claim`.
