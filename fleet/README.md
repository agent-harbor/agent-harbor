# SEC-518: the ah-cli half (a fleet task)

`ah-cli-speech-private.patch` is the `ah-cli` half of SEC-518. The rest of
the fix is on the branch that carries this directory,
`claude/speech-tap-security-etpfey`, which moves both speech taps out of the
shared `/tmp`. The session that wrote the patch could not build `ah-cli`, so
**the patch has not been compiled as part of the crate**. Its new module was
compiled and tested on its own (see [Verified so far](#verified-so-far)).

**Land the patch in the same landing as this branch, never apart, and delete
`fleet/` in that landing.**

## Why the halves land together

The taps on this branch capture into a private directory:

- The Linux speech-dispatcher module
  (`fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py`) uses
  `$XDG_RUNTIME_DIR/ah-speech/`, falling back to `/tmp/ah-speech-<euid>/`.
  `AH_SPEECH_SOCKET` still overrides it, but its directory must already be
  private.
- The macOS provider extension (`fixtures/computer-use/speech-provider/`)
  uses `<per-user temp dir>/dev.agentharbor.computer-use.speech-provider.tap/ah-speech/`.
  That is the extension's own sandbox temporary directory, so the extension
  needs no sandbox file exception.
- Both refuse a directory that is not their own `0700` directory. The macOS
  tap also refuses a configuration file that is not a private regular file
  of its account's.

`ah` at this branch's base still works in the shared `/tmp`:

- it listens on `/tmp/ah-speech-*.sock`, made `0666`;
- it reads `/tmp/ah-speech-*.sock.log`;
- it writes `/tmp/ah-speech-provider.json` at `0644`, following links, often
  as root.

So this branch alone breaks the capture: `ah desktop sr-get-speech` finds
nothing.

- The source half of
  `tests/computer-use/e2e_macos_speech_provider_captures_text_and_kind.sh`
  fails §6, "the tap and the CLI agree on the socket and config paths".
- These Linux Orca e2e tests would fail:
  - `e2e_linux_orca_form_labels_required_state_and_alerts.sh`
  - `e2e_linux_orca_read_all_matches_golden_transcript.sh`
  - `e2e_linux_appium_and_orca_run_concurrently_without_loss.sh`

The patch alone leaves both taps writing world-readable captures to `/tmp`.

## What the patch changes

All under `crates/ah-cli/src/use_cmd/desktop/`, plus one e2e script.

- `speech_runtime.rs` (new, `std` and `libc` only) owns where the capture
  lives and how its files are opened:
  - On Linux, the module's rule applies. As root for another user, the
    environment is ignored and `/run/user/<uid>` is used under the same rule.
  - On macOS, the per-user temp dir comes from
    `confstr(_CS_DARWIN_USER_TEMP_DIR)`. As root for another user, it comes
    from `/usr/bin/getconf DARWIN_USER_TEMP_DIR` run as that user, with an
    empty environment and a bounded read.
  - **Capture owner.** Run as root under `sudo`, `ah` captures for
    `SUDO_UID`/`SUDO_GID`, but only when both are plain decimal ids
    (review finding 2). It creates the directory, the provider
    configuration, the log and the socket, and hands them to that user
    through the descriptor (`fchown`, `lchown` for the socket). It creates
    them only under a parent that is the owner's or a sticky directory of
    root's.
  - **Pid file.** The pid file is never handed over. `sr-stop` signals the
    pid only when the file is its own single-name regular file holding a pid
    above 1.
  - **Socket.** The socket is `0600` (it was `0666`). It is removed only
    when it is a socket of the owner's or of this account's.
  - **Provider configuration.** It is written into the private directory
    with `O_EXCL | O_NOFOLLOW`, after unlinking whatever was there, so a
    planted file or link is replaced, never written through.
  - **Logs.** They are opened with `O_NOFOLLOW | O_NONBLOCK` and must be
    single-name regular files of the owner's. They are read only from a
    private directory.
  - **Old `/tmp` entries.** `LEGACY_SHARED_PATHS` lists them. `sr-start`
    removes those the running account owns (review finding 4).
- `speech.rs`:
  - every `sr-*` verb's `--socket` is optional and defaults to the private
    directory, resolved at run time;
  - the socket, the configuration, the log and the pid file go through
    `speech_runtime`;
  - the `speech_log_path` test no longer names `/tmp`.
- `macos_isolated.rs`: the dispatched notification capture forwards
  `--socket` only when the operator named one. The inner leg runs as the
  executor account and resolves its own default.
- `mod.rs`: `#[cfg(unix)] pub mod speech_runtime;`.
- `tests/computer-use/e2e_macos_voiceover_notification_fallback_on_older_image.sh`:
  - the socket comes from `vo_capture_socket`;
  - the log is read with `sudo`;
  - an unreadable log no longer passes for an empty one.

### Behaviour changes to know about

- `--help` no longer prints a default socket path. A clap default would run
  `getconf` whenever any `ah` command line is parsed.
- A directory named with `--socket` must already be the owner's and `0700`;
  only the default directory is created or tightened.
- Readers refuse a log whose directory has group or other permission bits.
- `sr-stop` warns instead of failing on a pid file it does not trust, and
  still stops the screen reader.
- On Linux the speech-dispatcher module is still not told about a
  non-default `--socket` (unchanged from before).

## Applying it

From the tip of `claude/speech-tap-security-etpfey` (the patch's
`base-commit` is on that branch):

```sh
git am -3 fleet/ah-cli-speech-private.patch
git rm -r fleet
git commit -m "chore(fleet): drop the applied SEC-518 ah-cli patch"
```

## Gates for the fleet

- `timeout 3000 cargo test -p ah-cli speech`, which includes the 17
  `speech_runtime::tests`
- `cargo fmt --check -p ah-cli`
- `cargo clippy -p ah-cli -- -D warnings`
- the macOS-only test in `macos_isolated.rs`
  (`the_notification_capture_forwards_only_an_explicit_socket`) and the CLI
  re-parse test beside it
- `just computer-use-speech-tap-files-test` (this branch's tap tests)
- the source halves of the three macOS e2e scripts
- live, on a provisioned macOS image:
  - `e2e_macos_speech_provider_captures_text_and_kind.sh`
  - `e2e_macos_voiceover_alert_assertion_after_submit.sh`
  - `e2e_macos_voiceover_notification_fallback_on_older_image.sh`
- with Orca on Linux, the three Orca e2e tests above

## Verified so far

On the patch commit `57afa00bb6` (base `659a44645f`):

- **Unit tests.** `speech_runtime.rs` compiled on its own, through a
  scratch crate that includes it by `#[path]`, with `libc`, `tempfile` and
  `serial_test`. All 17 tests pass on Linux, both as root and as the
  unprivileged `nobody`.
- **Lint and format.**
  - `cargo clippy --tests -- -D warnings` with the repository's
    `clippy.toml` is clean for both `x86_64-unknown-linux-gnu` and
    `aarch64-apple-darwin`.
  - `rustfmt --check` with the repository's `rustfmt.toml` is clean.
- **Mutations.** Ten mutations each turned their unit test red. Four of
  them put an original defect back:
  - the socket made `0666`;
  - the configuration written through what is there;
  - the Linux default back in the shared `/tmp`;
  - the log opened through a link.

  The other six drop a check:
  - the `nlink` check;
  - the pid-above-1 check;
  - the legacy cleanup's owner check;
  - the directory's mode check;
  - the directory's owner check;
  - the reader's directory check.

- **e2e source halves.**
  - T1's source half passes 8 of 8, §6 included (it fails without the
    patch).
  - T2 and T3's source halves have no failures.
  - `bash -n` is clean on the T3 script.

Not verified: `speech.rs` and `macos_isolated.rs` were never type-checked,
because nothing here built `ah-cli`.

## Open questions for a macOS host

1. **The sandboxed temp dir.** Does the sandboxed extension's
   `confstr(_CS_DARWIN_USER_TEMP_DIR)` end in
   `T/dev.agentharbor.computer-use.speech-provider.tap/`? Libc's dirhelper
   appends the sandbox container id, and for an app extension that should
   be its bundle id. If not, change `AH_TAP_EXTENSION_CONTAINER_ID`
   (`ah_speech_tap_files.h`) and `MACOS_EXTENSION_CONTAINER_ID`
   (`speech_runtime.rs`) together. A unit test pins the former to
   `Extension-Info.plist`.
2. **The live socket.** The App Sandbox lets the extension connect only to
   sockets under its container or `/private/var/run`. Its live socket
   connection to `ah` is therefore refused, as it was at the base, and
   `ah` reads the log instead. Should the socket move under the extension's
   container, or should the log stay the channel?
3. **Root and `getconf`.** Does `getconf DARWIN_USER_TEMP_DIR` run with only
   the user's uid and gid (no `launchctl asuser`) give the same directory
   the extension's session sees?
