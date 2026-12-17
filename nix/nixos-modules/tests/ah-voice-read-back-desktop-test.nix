# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test of the always-on listener's read-back on two real Wayland
# desktops (finding 138, issues/2026-12-10-ambient-voice-requests-need-a-
# confirm-surface-a-person-can-prove.org, "Real-session checks"):
#
# - `gnome`: GNOME on Wayland, GDM autologin. With the shipped
#   ah-background, whose notification allowlist is EMPTY, the read-back is
#   the launcher's confirm view and no notification is sent. Then the
#   read-back candidate build (`ah-background.readBackCandidate`: the same
#   source with ("gnome-shell", "GNOME") put on the allowlist; never shipped)
#   shows it as a GNOME Shell notification
#   (crates/ah-background/src/notifications.rs, `read_back`), and the
#   notification mechanism is checked on it.
# - `plasma`: Plasma 6 on Wayland, SDDM autologin, shipped build: the
#   read-back is the launcher's confirm view
#   (crates/ah-background/ui/launcher.slint, lib.rs
#   `LauncherConfirmPresenter`).
#
# The notification allowlist stays empty until this test has run under the
# VM isolation unit; that run (checks 1, 2 and 5 on the candidate) is what
# must pass before any non-empty allowlist may land. It validates the
# mechanism a non-empty allowlist would rely on; it does not by itself
# change what ships.
#
# Each runs the packaged `ah-background --always-on-audio` as a user service.
# There is no microphone and no transcription model:
#
# - the utterance is a 440 Hz tone played into a PipeWire null sink whose
#   monitor (remapped) is the default source, so the real capture path
#   (cpal -> ALSA -> PipeWire) and the threshold VAD hear it;
# - `AH_BACKGROUND_AH_BIN` is a stub `ah`: `task create --voice-prompt-file
#   ... --print-voice-prompt` prints the transcript the test wrote ("Harbor,
#   please <command>"), and `task create --prompt=<text>` appends the prompt
#   to /tmp/ah-test/tasks.log. One line there is one task created, exactly
#   as `AhCliAudioCommandRunner::create_confirmed_task` would create it.
#
# Clicks are real pointer input in the guest: an absolute uinput pointer
# (python-evdev, the same kind of device as QEMU's USB tablet, which udev
# tags ID_INPUT_MOUSE and libinput drives as an absolute pointer), placed
# by OCR (tesseract) of a screenshot. org.gnome.Shell.Eval needs
# --unsafe-mode and would bypass the input path under test, so it is not
# used; ydotool's relative motion is subject to pointer acceleration, so an
# absolute device is used instead.
#
# A "Run task" click targets the BUTTON only (`wait_for_button`): an OCR
# match counts only when no other word stands on its line right before,
# between or right after its words. The words "Run task" also appear inside
# text (a note says "choose Run task again"; the notification title is "Run
# this task?"), and a click there would test nothing.
#
# CAN prove (what a VM shows):
#   1. GNOME server identity and allowlist routing: org.freedesktop.
#      Notifications is owned by a process whose /proc/<pid>/exe is
#      gnome-shell (or .gnome-shell-wrapped) and GetServerInformation answers
#      ("gnome-shell", "GNOME", ...); the shipped build sends it no
#      notification and shows the confirm view instead; the candidate build
#      sends the read-back to that notification. On Plasma the read-back is
#      the confirm view.
#   2. ActionInvoked handling (candidate build): a click on the
#      notification's "Run task" creates exactly one task; a forged
#      ActionInvoked (right id, right nonce'd key) emitted by another D-Bus
#      client creates none; a notification another client put in place with
#      replaces_id (carrying our own action key) does not confirm when its
#      "Run task" is clicked.
#   3. The automation-session refusal and recovery: with a live `ah desktop`
#      registration of a current_user session, a click on "Run task" (relay
#      on GNOME with the candidate, view on Plasma) creates nothing, leaves
#      the read-back pending and shows the note; after the session ends, a
#      click creates one task.
#   4. Arming: in the confirm view, a click within 1 s of a re-arm (the
#      note) is ignored; a click after it confirms.
#   5. Fake-server refusal: a stub claiming ("gnome-shell", "GNOME") on the
#      Plasma session (plasmashell stopped) is refused by the shipped build
#      (empty allowlist): it is never sent Notify, and the confirm view is
#      shown instead. (The owner /proc/<pid>/exe check behind it is covered
#      by unit tests; it would refuse this stub too.)
#
# CANNOT prove: injected input vs a real person's input. uinput/ydotool and a
# physical device look the same to the guest (and to the compositor), so
# this test's clicks are themselves "injected" in that sense. XTEST, CGEvent
# and SendInput distinctions are out of scope; X11, macOS and Windows refuse
# on-device confirm in round 7 anyway.
#
# Status: WRITTEN, NOT RUN (a rule forbids launching VMs until the VM
# isolation unit lands). Run it later with
#   nix build -L .#checks.x86_64-linux.ah-voice-read-back-desktop-test
# or `just test-nixos-voice-read-back-desktop`; interactively with
#   nix run .#checks.x86_64-linux.ah-voice-read-back-desktop-test.driverInteractive

{
  pkgs,
  # A package providing bin/ah-background (the flake's `ah-background`).
  ahBackgroundPackage,
  # The same with ("gnome-shell", "GNOME") on the notification allowlist
  # (the flake's `ah-background.readBackCandidate`; never shipped).
  ahBackgroundCandidatePackage,
}:

let
  lib = pkgs.lib;
  uid = 1000;
  runtimeDir = "/run/user/${toString uid}";
  bus = "unix:path=${runtimeDir}/bus";

  utteranceWav = pkgs.runCommand "ah-test-utterance.wav" { nativeBuildInputs = [ pkgs.sox ]; } ''
    sox -n -r 48000 -c 1 -b 16 "$out" synth 1.0 sine 440 vol 0.5
  '';

  # The stub `ah`: transcription prints the test's transcript; a confirmed
  # task is one line in tasks.log; everything else succeeds silently.
  stubAh = pkgs.writeShellScript "ah" ''
    for arg in "$@"; do
      if [ "$arg" = --print-voice-prompt ]; then
        cat /tmp/ah-test/transcript
        exit 0
      fi
    done
    if [ "$1" = task ] && [ "$2" = create ]; then
      shift 2
      printf '%s\n' "$*" >> /tmp/ah-test/tasks.log
    fi
    exit 0
  '';

  pointerPython = pkgs.python3.withPackages (ps: [ ps.evdev ]);
  # An absolute pointer (ABS_X/ABS_Y 0..32767 + BTN_LEFT): udev's input_id
  # tags it ID_INPUT_MOUSE ("VMware's USB mouse" case), libinput drives it as
  # an absolute pointer over the whole output. Commands on the FIFO:
  # "click <fx> <fy>" with coordinates as fractions of the screen.
  pointerDaemon = pkgs.writeText "ah-test-pointer.py" ''
    import os, time
    from evdev import UInput, AbsInfo, ecodes as e
    MAX = 32767
    ui = UInput(
        {
            e.EV_KEY: [e.BTN_LEFT, e.BTN_RIGHT, e.BTN_MIDDLE],
            e.EV_ABS: [
                (e.ABS_X, AbsInfo(0, 0, MAX, 0, 0, 0)),
                (e.ABS_Y, AbsInfo(0, 0, MAX, 0, 0, 0)),
            ],
        },
        name="ah-test absolute pointer",
    )
    FIFO = "/run/ah-test-pointer"
    if not os.path.exists(FIFO):
        os.mkfifo(FIFO, 0o600)
    while True:
        with open(FIFO) as commands:
            for line in commands:
                parts = line.split()
                if len(parts) != 3:
                    continue
                ui.write(e.EV_ABS, e.ABS_X, round(float(parts[1]) * MAX))
                ui.write(e.EV_ABS, e.ABS_Y, round(float(parts[2]) * MAX))
                ui.syn()
                time.sleep(0.05)
                if parts[0] == "click":
                    ui.write(e.EV_KEY, e.BTN_LEFT, 1)
                    ui.syn()
                    time.sleep(0.06)
                    ui.write(e.EV_KEY, e.BTN_LEFT, 0)
                    ui.syn()
                    time.sleep(0.05)
  '';

  # Prints "<id> <nonce> <sender>" of the newest read-back Notify that the
  # notification server answered, from the dbus-monitor log.
  readBackParser = pkgs.writeText "ah-test-read-back.py" ''
    import re, sys
    text = open("/tmp/ah-test/dbus.log").read()
    messages = re.split(r"\n(?=\S)", text)
    calls, found = {}, None
    head = re.compile(r"^(method call|method return) .*?sender=(\S+) -> destination=(\S+) serial=(\d+)(?: reply_serial=(\d+))?")
    for message in messages:
        m = head.match(message)
        if not m:
            continue
        kind, sender, dest, serial, reply = m.groups()
        if kind == "method call" and "member=Notify" in message:
            key = re.search(r'"agent-harbor-run-task:([^"]+)"', message)
            if key:
                calls[(sender, serial)] = key.group(1)
        elif kind == "method return" and (dest, reply) in calls:
            nid = re.search(r"uint32 (\d+)", message)
            if nid:
                found = (nid.group(1), calls[(dest, reply)], dest)
    if not found:
        sys.exit(1)
    print(" ".join(found))
  '';

  fakeServerPython = pkgs.python3.withPackages (ps: [ ps.dbus-next ]);
  # A notification server that claims to be GNOME Shell. Its process is
  # python, so the read-back must refuse it before Notify.
  fakeServer = pkgs.writeText "ah-test-fake-gnome-shell.py" ''
    import asyncio
    from dbus_next import BusType
    from dbus_next.aio import MessageBus
    from dbus_next.service import ServiceInterface, method

    def log(line):
        with open("/tmp/ah-test/fake-server.log", "a") as f:
            f.write(line + "\n")

    class Notifications(ServiceInterface):
        def __init__(self):
            super().__init__("org.freedesktop.Notifications")

        @method()
        def GetCapabilities(self) -> "as":
            log("GetCapabilities")
            return ["actions", "body", "persistence"]

        @method()
        def GetServerInformation(self) -> "ssss":
            log("GetServerInformation")
            return ["gnome-shell", "GNOME", "49.0", "1.2"]

        @method()
        def Notify(self, app: "s", replaces: "u", icon: "s", summary: "s", body: "s",
                   actions: "as", hints: "a{sv}", timeout: "i") -> "u":
            log("Notify " + summary)
            return 1

        @method()
        def CloseNotification(self, nid: "u"):
            log("CloseNotification")

    async def main():
        bus = await MessageBus(bus_type=BusType.SESSION).connect()
        bus.export("/org/freedesktop/Notifications", Notifications())
        reply = await bus.request_name("org.freedesktop.Notifications")
        log("RequestName " + str(reply))
        await asyncio.Future()

    asyncio.run(main())
  '';

  tools = pkgs.symlinkJoin {
    name = "ah-voice-read-back-test-tools";
    paths = [
      # Run a command as alice in her graphical session.
      (pkgs.writeShellScriptBin "ah-test-as-alice" ''
        exec ${pkgs.util-linux}/bin/runuser -u alice -- env \
          XDG_RUNTIME_DIR=${runtimeDir} DBUS_SESSION_BUS_ADDRESS=${bus} \
          PATH=/run/current-system/sw/bin "$@"
      '')
      (pkgs.writeShellScriptBin "ah-test-click" ''
        while [ ! -p /run/ah-test-pointer ]; do sleep 0.1; done
        printf 'click %s %s\n' "$1" "$2" > /run/ah-test-pointer
        sleep 0.2
      '')
      # The fake microphone: a null sink whose monitor, remapped, is the
      # default source. Run as alice.
      (pkgs.writeShellScriptBin "ah-test-fake-mic" ''
        set -eu
        pactl load-module module-null-sink sink_name=ahfake
        pactl load-module module-remap-source master=ahfake.monitor source_name=ahmic
        pactl set-default-source ahmic
      '')
      # Say "Harbor, please <command>": write the stub's transcript, play the
      # tone into the fake microphone. Run as alice.
      (pkgs.writeShellScriptBin "ah-test-say" ''
        set -eu
        printf 'Harbor, please %s\n' "$1" > /tmp/ah-test/transcript
        paplay --device=ahfake ${utteranceWav}
      '')
      (pkgs.writeShellScriptBin "ah-test-read-back" ''
        exec ${pkgs.python3}/bin/python3 ${readBackParser}
      '')
      (pkgs.writeShellScriptBin "ah-test-fake-server" ''
        exec ${fakeServerPython}/bin/python3 ${fakeServer}
      '')
      # An `ah desktop` session in current_user mode, as the registry sees
      # it: a live process registered in desktop-entities (pid and its
      # start time) with metadata naming current_user.
      # Usage: ah-test-automation start|stop <session id>. Run as alice.
      (pkgs.writeShellScriptBin "ah-test-automation" ''
        set -eu
        reg=${runtimeDir}/agent-harbor/desktop-entities
        meta=/tmp/ah-desktop-session-metadata
        id=$2
        if [ "$1" = start ]; then
          mkdir -p "$reg" "$meta"
          nohup sleep 100000 >/dev/null 2>&1 &
          pid=$!
          start=$(cut -d' ' -f22 /proc/$pid/stat)
          echo "$pid" > "/tmp/ah-test/automation-$id.pid"
          printf '{"sessionId":"%s","hostId":"vm","executionMode":"current_user","ownerAccount":"alice","displayHandle":"wayland-0","accessibilityHandle":"atspi","appiumEndpoint":"http://127.0.0.1:4723","remoteView":{"provider":"none","state":"stopped"},"artifactsDir":"/tmp","state":"ready"}\n' \
            "$id" > "$meta/$id.json"
          printf '{"id":"%s","kind":"desktop","profile":"default","pid":%s,"started_at":"2026-01-01T00:00:00Z","pid_start_time":%s,"owner_pid":%s,"owner_pid_start_time":%s,"idle_timeout_seconds":0,"last_active_at":"2026-01-01T00:00:00Z","schema_version":1}\n' \
            "$id" "$pid" "$start" "$pid" "$start" > "$reg/.$id.tmp"
          mv "$reg/.$id.tmp" "$reg/$id.json"
        else
          rm -f "$reg/$id.json"
          kill "$(cat "/tmp/ah-test/automation-$id.pid")" || true
        fi
      '')
    ];
  };

  backgroundService = package: {
    environment = {
      AH_BACKGROUND_AH_BIN = "${stubAh}";
      AH_BACKGROUND_VOICE_SILENCE_TIMEOUT_MS = "400";
      AH_BACKGROUND_VOICE_SAVE_AUDIO = "false";
      XDG_SESSION_TYPE = "wayland";
      WAYLAND_DISPLAY = "wayland-0";
      DBUS_SESSION_BUS_ADDRESS = bus;
    };
    serviceConfig.ExecStart = "${package}/bin/ah-background --always-on-audio";
  };

  common =
    { ... }:
    {
      imports = [ "${pkgs.path}/nixos/tests/common/user-account.nix" ];
      virtualisation.memorySize = 4096;
      virtualisation.cores = 2;
      services.displayManager.autoLogin = {
        enable = true;
        user = "alice";
      };
      services.pipewire = {
        enable = true;
        alsa.enable = true;
        pulse.enable = true;
      };
      boot.kernelModules = [ "uinput" ];
      environment.systemPackages = [
        tools
        pkgs.glib # gdbus
        pkgs.pulseaudio # pactl, paplay (clients of pipewire-pulse)
      ];
      systemd.tmpfiles.rules = [ "d /tmp/ah-test 1777 root root -" ];

      systemd.services.ah-test-pointer = {
        wantedBy = [ "multi-user.target" ];
        serviceConfig.ExecStart = "${pointerPython}/bin/python3 ${pointerDaemon}";
      };

      # Started by the test once the desktop is up and the fake microphone
      # is the default source. XDG_SESSION_TYPE and WAYLAND_DISPLAY are
      # pinned to what the session is (the test checks wayland-0 exists)
      # rather than relying on each desktop importing them into the user
      # manager.
      systemd.user.services.ah-background = backgroundService ahBackgroundPackage;
      # The read-back candidate (GNOME on the allowlist), started by the
      # test in place of the shipped build for the notification checks.
      systemd.user.services.ah-background-candidate = backgroundService ahBackgroundCandidatePackage;
      systemd.user.services.ah-test-dbus-monitor.serviceConfig.ExecStart =
        "${pkgs.runtimeShell} -c 'exec ${pkgs.dbus}/bin/dbus-monitor --session > /tmp/ah-test/dbus.log 2>&1'";
    };
in
pkgs.testers.runNixOSTest {
  name = "ah-voice-read-back-desktop-test";

  nodes = {
    gnome =
      { ... }:
      {
        imports = [ common ];
        services.displayManager.gdm.enable = true;
        services.desktopManager.gnome.enable = true;
        environment.gnome.excludePackages = [ pkgs.gnome-tour ];
      };

    plasma =
      { ... }:
      {
        imports = [ common ];
        services.displayManager.sddm = {
          enable = true;
          wayland.enable = true;
        };
        services.displayManager.defaultSession = "plasma";
        services.desktopManager.plasma6.enable = true;
        environment.plasma6.excludePackages = [ pkgs.kdePackages.plasma-welcome ];
      };
  };

  testScript = ''
    import os, re, shlex, subprocess, tempfile, time

    SHOTS = tempfile.mkdtemp(prefix="ah-voice-read-back-")
    TESSERACT = "${pkgs.tesseract}/bin/tesseract"
    MAGICK = "${pkgs.imagemagick}/bin/magick"
    T = "${tools}/bin"

    def as_alice(m, cmd):
        return m.succeed(f"{T}/ah-test-as-alice {cmd}")

    def screen_words(m):
        """Words on screen: (text, x, y, w, h) in screen pixels, and the size."""
        path = os.path.join(SHOTS, f"{m.name}-{time.time_ns()}.png")
        m.screenshot(path)
        with open(path, "rb") as f:
            head = f.read(24)
        width, height = int.from_bytes(head[16:20], "big"), int.from_bytes(head[20:24], "big")
        words = []
        # Light-on-dark and dark-on-light text: OCR both polarities, 3x up.
        for negate in (False, True):
            big = f"{path}.{int(negate)}.png"
            subprocess.run([MAGICK, path, "-resize", "300%", "-colorspace", "Gray"]
                           + (["-negate"] if negate else []) + [big], check=True)
            tsv = subprocess.run([TESSERACT, big, "-", "--psm", "11", "tsv"],
                                 check=True, capture_output=True, text=True).stdout
            for line in tsv.splitlines()[1:]:
                f = line.split("\t")
                if len(f) < 12 or not f[11].strip():
                    continue
                x, y, w, h = (int(v) / 3 for v in f[6:10])
                words.append((re.sub(r"[^a-z0-9]", "", f[11].lower()), x, y, w, h))
        return words, width, height

    def find_phrase(words, phrase, near=None, alone=False):
        """Centre of `phrase` (consecutive words on one line), nearest `near`.

        With `alone`, only a match that stands alone on its line counts (a
        button label): no other word right before it, between its words or
        right after it. OCR of both polarities reports most words twice;
        a word overlapping a matched word is that word, not a neighbour."""
        phrase = phrase.lower().split()
        hits = []
        for first in words:
            if first[0] != phrase[0]:
                continue
            chain = [first]
            for p in phrase[1:]:
                last = chain[-1]
                nxt = [c for c in words if c[0] == p
                       and 0 <= c[1] - (last[1] + last[3]) <= 3 * last[4]
                       and abs(c[2] - last[2]) <= 0.6 * last[4]]
                if not nxt:
                    break
                chain.append(min(nxt, key=lambda c: c[1]))
            else:
                x0, x1 = chain[0][1], chain[-1][1] + chain[-1][3]
                y0 = min(c[2] for c in chain)
                y1 = max(c[2] + c[4] for c in chain)
                if alone:
                    h = max(c[4] for c in chain)
                    overlaps = lambda w: any(
                        w[1] < c[1] + c[3] and c[1] < w[1] + w[3] for c in chain)
                    neighbours = [w for w in words
                                  if not overlaps(w)
                                  and abs(w[2] - chain[0][2]) <= 0.6 * h
                                  and w[1] + w[3] >= x0 - 1.5 * h
                                  and w[1] <= x1 + 1.5 * h]
                    if neighbours:
                        continue
                hits.append(((x0 + x1) / 2, (y0 + y1) / 2))
        if not hits:
            return None
        if near:
            hits.sort(key=lambda h: (h[0] - near[0]) ** 2 + (h[1] - near[1]) ** 2)
        return hits[0]

    def wait_for_phrase(m, phrase, timeout=90, near_phrase=None, alone=False):
        """Wait until `phrase` is on screen; its centre as screen fractions."""
        deadline = time.monotonic() + timeout
        while True:
            words, width, height = screen_words(m)
            near = find_phrase(words, near_phrase) if near_phrase else None
            hit = find_phrase(words, phrase, near, alone)
            if hit and (near_phrase is None or near):
                return (hit[0] / width, hit[1] / height)
            if time.monotonic() > deadline:
                raise Exception(f"{m.name}: '{phrase}' not on screen (shots in {SHOTS})")
            time.sleep(1)

    def wait_for_button(m, label, timeout=90, near_phrase=None):
        """Wait until a button labelled `label` is on screen (the label alone
        on its line, not the same words inside other text); its centre."""
        return wait_for_phrase(m, label, timeout, near_phrase, alone=True)

    def phrase_absent(m, phrase, alone=False):
        words, _, _ = screen_words(m)
        return find_phrase(words, phrase, alone=alone) is None

    def click(m, at):
        m.succeed(f"{T}/ah-test-click {at[0]:.4f} {at[1]:.4f}")

    def tasks(m):
        return m.succeed("cat /tmp/ah-test/tasks.log 2>/dev/null || true").splitlines()

    def wait_for_tasks(m, expected, timeout=30):
        m.wait_until_succeeds(
            f"test $(cat /tmp/ah-test/tasks.log 2>/dev/null | wc -l) -ge {len(expected)}",
            timeout=timeout)
        time.sleep(3)  # and no second one follows
        assert tasks(m) == expected, f"tasks: {tasks(m)!r}, expected {expected!r}"

    def say(m, command):
        as_alice(m, f"{T}/ah-test-say {shlex.quote(command)}")

    def read_back(m, previous=None):
        """[id, nonce, sender] of a new read-back notification."""
        for _ in range(60):
            out = m.execute(f"{T}/ah-test-read-back")[1].split()
            if out and (previous is None or out[1] != previous[1]):
                return out
            time.sleep(1)
        raise Exception(f"{m.name}: no new read-back notification")

    def start_session(m, owner_check):
        m.wait_for_unit("display-manager.service")
        m.wait_for_file("${runtimeDir}/wayland-0")
        m.wait_for_unit("default.target", "alice")
        m.wait_for_unit("ah-test-pointer.service")
        m.wait_until_succeeds(
            f"{T}/ah-test-as-alice gdbus call --session -d org.freedesktop.DBus "
            "-o /org/freedesktop/DBus -m org.freedesktop.DBus.GetNameOwner "
            f"org.freedesktop.Notifications && pgrep -u alice -f {owner_check}",
            timeout=180)
        as_alice(m, f"{T}/ah-test-fake-mic")
        as_alice(m, "systemctl --user start ah-test-dbus-monitor.service")
        as_alice(m, "systemctl --user start ah-background.service")
        m.wait_until_succeeds(f"{T}/ah-test-as-alice systemctl --user is-active ah-background.service")
        time.sleep(5)

    def server_identity(m):
        owner = re.search(r"'(:[0-9.]+)'", as_alice(m,
            "gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus "
            "-m org.freedesktop.DBus.GetNameOwner org.freedesktop.Notifications")).group(1)
        pid = re.search(r"uint32 (\d+)", as_alice(m,
            "gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus "
            f"-m org.freedesktop.DBus.GetConnectionUnixProcessID {owner}")).group(1)
        exe = m.succeed(f"readlink /proc/{pid}/exe").strip()
        info = as_alice(m,
            "gdbus call --session -d org.freedesktop.Notifications "
            "-o /org/freedesktop/Notifications "
            "-m org.freedesktop.Notifications.GetServerInformation")
        m.log(f"notification server: owner {owner} pid {pid} exe {exe} info {info.strip()}")
        return os.path.basename(exe), info

    # ------------------------------------------------------------------ GNOME
    gnome.start()
    start_session(gnome, "gnome-shell")
    gnome.send_key("esc")  # leave the overview GNOME starts in

    with subtest("GNOME: the notification server is GNOME Shell (check 1)"):
        exe, info = server_identity(gnome)
        assert exe in ("gnome-shell", ".gnome-shell-wrapped"), exe
        assert info.strip().startswith("('gnome-shell', 'GNOME',"), info

    with subtest("GNOME, shipped build: empty allowlist, so the confirm view, no notification (1)"):
        say(gnome, "list the open issues")
        wait_for_button(gnome, "run task")  # the launcher's confirm view
        gnome.fail(f"{T}/ah-test-read-back")  # no read-back Notify was sent
        assert tasks(gnome) == [], tasks(gnome)
        # Ends the pending read-back with its process; the candidate takes over.
        as_alice(gnome, "systemctl --user stop ah-background.service")
        as_alice(gnome, "systemctl --user start ah-background-candidate.service")
        gnome.wait_until_succeeds(
            f"{T}/ah-test-as-alice systemctl --user is-active ah-background-candidate.service")
        time.sleep(5)

    with subtest("GNOME, candidate: a forged ActionInvoked confirms nothing; Run task confirms once (2)"):
        say(gnome, "summarize the open pull requests")
        rb1 = read_back(gnome)
        nid, nonce, ah_name = rb1
        run = wait_for_button(gnome, "run task")
        # Past the notification's 1 s arming, so only the sender checks can
        # refuse the forged signal.
        time.sleep(2)
        key = shlex.quote(f"'agent-harbor-run-task:{nonce}'")
        for dest in ("", f"--dest {ah_name}"):
            as_alice(gnome,
                f"gdbus emit --session {dest} --object-path /org/freedesktop/Notifications "
                f"--signal org.freedesktop.Notifications.ActionInvoked 'uint32 {nid}' {key}")
        time.sleep(3)
        assert tasks(gnome) == [], tasks(gnome)
        click(gnome, run)
        wait_for_tasks(gnome, ["--prompt=summarize the open pull requests"])
        # the read-back is over: its notification is withdrawn
        gnome.wait_until_succeeds("grep -q 'member=CloseNotification' /tmp/ah-test/dbus.log")

    with subtest("GNOME, candidate: a click while automation runs is held; after it ends, one task (3)"):
        as_alice(gnome, f"{T}/ah-test-automation start vmsessiona")
        say(gnome, "rerun the flaky test")
        rb2 = read_back(gnome, rb1)
        click(gnome, wait_for_button(gnome, "run task"))
        wait_for_phrase(gnome, "has not run")  # the note
        assert tasks(gnome) == ["--prompt=summarize the open pull requests"], tasks(gnome)
        as_alice(gnome, f"{T}/ah-test-automation stop vmsessiona")
        # the read-back is resident: still pending, now in the message list
        if phrase_absent(gnome, "run task", alone=True):
            gnome.send_key("meta_l-v")
        click(gnome, wait_for_button(gnome, "run task", timeout=15))
        wait_for_tasks(gnome, ["--prompt=summarize the open pull requests",
                               "--prompt=rerun the flaky test"])
        gnome.send_key("esc")

    with subtest("GNOME, candidate: a notification put in place by another client does not confirm (2)"):
        say(gnome, "delete the staging database")
        nid, nonce, _ = read_back(gnome, rb2)
        replaced = as_alice(gnome,
            "gdbus call --session -d org.freedesktop.Notifications "
            "-o /org/freedesktop/Notifications -m org.freedesktop.Notifications.Notify "
            f"Mallory {nid} \"\" \"Replaced by another client\" \"something else\" "
            + shlex.quote(f"['agent-harbor-run-task:{nonce}', 'Run task']")
            + " " + shlex.quote("{'urgency': <byte 2>, 'resident': <true>}") + " 0")
        gnome.log(f"replacement Notify({nid}) -> {replaced.strip()}")
        click(gnome, wait_for_button(gnome, "run task", near_phrase="replaced by another"))
        time.sleep(5)
        assert len(tasks(gnome)) == 2, tasks(gnome)

    gnome.shutdown()

    # ----------------------------------------------------------------- Plasma
    plasma.start()
    start_session(plasma, "plasmashell")

    with subtest("Plasma: not allowlisted, so the read-back is the confirm view (1)"):
        exe, info = server_identity(plasma)
        assert "gnome-shell" not in info, info
        as_alice(plasma, f"{T}/ah-test-automation start vmsessiona")
        say(plasma, "open the release checklist")
        wait_for_button(plasma, "run task")
        plasma.fail(f"{T}/ah-test-read-back")  # no read-back Notify was sent

    with subtest("Plasma: automation holds the view's click (3)"):
        # Focus the view first: a focus change re-arms "Run task".
        click(plasma, wait_for_phrase(plasma, "agent harbor heard"))
        time.sleep(2)
        click(plasma, wait_for_button(plasma, "run task"))
        wait_for_phrase(plasma, "automation is running")  # the note; still pending
        assert tasks(plasma) == [], tasks(plasma)

    with subtest("Plasma: a click inside the arming window is ignored, one after it confirms (3, 4)"):
        # Measured with the note shown, so the button no longer moves. The
        # note itself says "choose Run task again": only the button counts.
        run = wait_for_button(plasma, "run task")
        # A held click under another session (same-length id, so the note
        # changes text but not layout, which re-arms "Run task"), then,
        # within 1 s and with no automation left, a click arming must ignore.
        at = f"{run[0]:.4f} {run[1]:.4f}"
        auto = f"{T}/ah-test-as-alice {T}/ah-test-automation"
        plasma.succeed(
            f"{auto} start vmsessionb && {auto} stop vmsessiona && "
            f"{T}/ah-test-click {at} && sleep 0.2 && "
            f"{auto} stop vmsessionb && sleep 0.1 && {T}/ah-test-click {at}")
        time.sleep(2)
        assert tasks(plasma) == [], tasks(plasma)
        wait_for_phrase(plasma, "vmsessionb")  # the second note: that click was held
        click(plasma, run)  # armed, no automation
        wait_for_tasks(plasma, ["--prompt=open the release checklist"])

    with subtest("Plasma: a fake ('gnome-shell', 'GNOME') server gets no read-back (5)"):
        as_alice(plasma, "systemctl --user stop plasma-plasmashell.service")
        plasma.wait_until_fails("pgrep -u alice -f plasmashell")
        as_alice(plasma, "systemd-run --user --unit ah-test-fake-server "
                         "--setenv=DBUS_SESSION_BUS_ADDRESS=${bus} "
                         f"{T}/ah-test-fake-server")
        plasma.wait_until_succeeds("grep -q 'RequestName' /tmp/ah-test/fake-server.log")
        plasma.succeed("grep -q 'RequestName 1' /tmp/ah-test/fake-server.log")  # primary owner
        exe, info = server_identity(plasma)
        assert info.strip().startswith("('gnome-shell', 'GNOME',"), info
        say(plasma, "archive last week's logs")
        wait_for_button(plasma, "run task")  # the confirm view stood in
        plasma.succeed("grep -q GetServerInformation /tmp/ah-test/fake-server.log")
        plasma.fail("grep -q '^Notify' /tmp/ah-test/fake-server.log")
        assert len(tasks(plasma)) == 1, tasks(plasma)
  '';
}
