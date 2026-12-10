# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC27 — Family A base image: `ah-linux-nixos-base`.
#
# A flake-built NixOS configuration that produces a Layer-2 AH base
# image suitable for the SC15 incus harness and other substrates
# (Tart, docker, KubeVirt). The image carries:
#
# - The flake-built `pkgs.ah` derivation (system-wide).
# - `services.openssh` so the SC15 harness can SSH in.
# - The dormant `ah-enrollment-daemon` systemd unit + service users
#   (`ah-enroll`, `ah-enroll-admin`, `ah-enroll-client`) — these are
#   inherited from the existing `nixosModules/ah-enrollment-daemon.nix`
#   module and flipped to `enable = true` so the unit starts at boot.
# - An `agent` user (UID 605, HOME /home/agent) matching SC21 E1.
# - A `bootstrap-from-carrier` oneshot systemd unit that mirrors the
#   shape of `packaging/macos/com.agent-harbor.bootstrap.plist`.
# - cloud-init enabled so cloud BI1 carriers work.
# - The `ah-imds-firewall` oneshot (Cloud-VM-Bootstrap-Wire.md § 6), which
#   rejects every account's packets to the instance-metadata service but the
#   enrollment daemon's.
#
# This module is consumed in two ways:
#
# 1. The flake exposes a `nixosConfigurations.ah-linux-nixos-base-<system>`
#    attribute (see `nix/sc27-base-images.nix`) so operators can run
#    `nix build .#nixosConfigurations.ah-linux-nixos-base-aarch64-linux.config.system.build.toplevel`
#    or any other built artifact.
# 2. Per-role compositions in `tests/sc15-incus/nixos-configs/` import
#    this module as their baseline and add role-specific configuration
#    (k3s control plane, nomad client, mock-cloud HTTP responder, etc.).
#
# References:
#   - specs/Cloud-VM-Base-Images.md §3 (base image contents).
#   - specs/Executor-Enrollment.md §2.3.1 (UID/group plan).
#   - specs/Cloud-VM-Bootstrap-Wire.md (BI carriers).
#   - nix/nixos-modules/ah-enrollment-daemon.nix (dormant package contract).
#
# Note on the UIDs: the spec gives `agent` as UID 2000 and does not pin
# `ah-enroll`. The SC27 task brief asks for UID 602 for `ah-enroll` and
# UID 605 for `agent`, matching the Tart image's setup. We use those
# numbers here so all flake-built artifacts share a stable UID map.

{
  config,
  pkgs,
  lib,
  modulesPath,
  ...
}:

let
  # The unified `agent-harbor` package contains `ah`, the FUSE host,
  # AI tools, sandbox-tools etc. Falling back to `pkgs.ah` keeps this
  # module composable in test contexts that overlay a minimal `ah`
  # binary (the SC15 harness's `common.nix` does this). The AgentHarborFS daemon
  # is intentionally resolved separately below; a CLI package is not a valid
  # substitute for `bin/agentharborfs-daemon`.
  ahPackage = pkgs.agent-harbor or pkgs.ah;

  # ------------------------------------------------------------------
  # Playwright browser-automation backend (M0 Phase 1).
  #
  # `ah browser run-script` selects the PLAYWRIGHT backend when
  # `AH_BROWSER_SCRIPT_BACKEND=playwright`; the Node runtime it spawns
  # (`crates/ah-cli/src/browser_playwright_runtime.js`, launched via
  # `node -e`) does `require('playwright')` and drives chromium located
  # through `PLAYWRIGHT_BROWSERS_PATH`. This mirrors the devshell's
  # Playwright-on-nix wiring (nix/devshell.nix:646-649) declaratively.
  playwrightBrowsers = pkgs.playwright-driver.browsers;

  # nixpkgs ships the automation library as `playwright-core`
  # (`pkgs.playwright-driver`) — there is no bare `playwright` node
  # package in the store, and this image has no yarn-installed
  # `node_modules` (the devshell resolves `require('playwright')` against
  # the repo checkout, which the guest lacks). The harvester API the
  # runtime uses (chromium/firefox `launch`, `newContext`, `newPage`) is
  # fully provided by playwright-core, whose `index.js` re-exports the
  # same top-level object as the `playwright` package. Expose a
  # `NODE_PATH` directory that aliases both names to playwright-core so
  # the bare `require('playwright')` resolves in the guest. Node resolves
  # by directory name + package.json `exports`, so the differing package
  # name inside is irrelevant.
  playwrightNodePath = pkgs.linkFarm "ah-playwright-node-path" [
    {
      name = "playwright";
      path = pkgs.playwright-driver;
    }
    {
      name = "playwright-core";
      path = pkgs.playwright-driver;
    }
  ];
in
{
  imports = [
    ./nixos-modules/ah-enrollment-daemon.nix
    ./nixos-modules/agentharborfs-daemon.nix
    ./nixos-modules/ah-imds-firewall.nix
  ];

  # --------------------------------------------------------------------
  # Identity + access
  # --------------------------------------------------------------------

  system.stateVersion = lib.mkDefault "26.05";

  # `ah-enroll` UID 602 — pinned per SC27 brief.
  users.users.ah-enroll = {
    uid = lib.mkForce 602;
    isSystemUser = lib.mkForce true;
    group = "ah-enroll";
    description = "Agent Harbor enrollment-daemon service user";
    # mkForce + the new `/var/lib/ah` layout: the imported
    # ah-enrollment-daemon.nix sets `home = cfg.stateDir`, and the
    # `services.agent-harbor.enrollment-daemon.stateDir` override below
    # pins that to `/var/lib/ah/enrollment-daemon`. Keep this explicit
    # home in lockstep (the old `/var/lib/agent-harbor/...` value
    # conflicted with the stateDir override and the tmpfiles rules).
    home = lib.mkForce "/var/lib/ah/enrollment-daemon";
    createHome = false;
    # mkForce: the imported ah-enrollment-daemon.nix module also pins a
    # shell ("/sbin/nologin") for this service user. Both definitions
    # carry default priority, so without mkForce the option has a
    # conflicting-definition error and the whole NixOS config (and thus
    # the SC27 Family A image build) fails to evaluate. Pin the
    # store-resolved nologin so the image build is deterministic.
    shell = lib.mkForce "${pkgs.shadow}/bin/nologin";
    extraGroups = [
      "ah-enroll-admin"
      "ah-enroll-client"
    ];
  };
  users.groups.ah-enroll.gid = lib.mkForce 602;

  # `agent` user — UID 605 per SC27 brief; SC21 E1 group memberships.
  #
  # NixOS forbids `isNormalUser` with a UID below 1000 (the normal-user
  # range starts at 1000). The SC27 brief pins UID 605 to match the Tart
  # image's UID map, so this is provisioned as a system user with an
  # explicit interactive shell + home instead — the `agent` account still
  # gets `/home/agent` and a login shell, it just lives in the
  # system-UID range like the other AH service accounts.
  users.users.agent = {
    uid = 605;
    isSystemUser = true;
    group = "agent";
    home = "/home/agent";
    createHome = true;
    shell = pkgs.bashInteractive + "/bin/bash";
    extraGroups = [
      "ah-enroll-client"
      "wheel"
      # The SC21 E1 spec also adds the `agent` user to a workspace-
      # writable group; we keep that minimal here so per-role
      # configurations can extend as needed.
    ];
  };
  users.groups.agent.gid = 605;

  # Project VM recipes and in-guest development services need to perform
  # privileged setup inside an isolated development VM: installing a freshly
  # built `ah` binary, preparing shared workspace ownership, and launching
  # filesystem snapshot services. Keep this passwordless so non-interactive
  # recipe stages and agent sessions do not hang at a sudo prompt.
  security.sudo = {
    enable = lib.mkDefault true;
    extraRules = [
      {
        users = [ "agent" ];
        commands = [
          {
            command = "ALL";
            options = [ "NOPASSWD" ];
          }
        ];
      }
    ];
  };

  # --------------------------------------------------------------------
  # SSH (BI1 cloud-init populates authorized_keys at first boot)
  # --------------------------------------------------------------------
  services.openssh = {
    enable = true;
    settings = {
      PermitRootLogin = lib.mkDefault "no";
      PasswordAuthentication = lib.mkDefault false;
    };
  };

  # --------------------------------------------------------------------
  # cloud-init
  # --------------------------------------------------------------------
  # Required for BI1 (NoCloud user-data) carriers. The bootstrap
  # service below runs after `cloud-config.service` so cloud-init
  # `write_files` has delivered the carrier before we try to read it.
  services.cloud-init = {
    enable = lib.mkDefault true;
    network.enable = lib.mkDefault true;
  };

  # --------------------------------------------------------------------
  # VM powerdown
  # --------------------------------------------------------------------
  # Recipe finalization asks QEMU to shut down the guest with the ACPI power
  # button (`system_powerdown`) before capturing the resulting disk image. Make
  # that path explicit in the base image so a clean shutdown does not depend on
  # backend defaults.
  services.acpid = {
    enable = true;
    powerEventCommands = ''
      ${pkgs.systemd}/bin/systemctl poweroff
    '';
  };

  services.logind.settings.Login = {
    HandlePowerKey = "poweroff";
    HandlePowerKeyLongPress = "poweroff";
  };

  # --------------------------------------------------------------------
  # System packages
  # --------------------------------------------------------------------
  environment.systemPackages = [
    ahPackage
    pkgs.agentharborfs-interpose-shim
    pkgs.curl
    pkgs.git
    pkgs.jq
    pkgs.iputils
    # The dependency warmup verifies its bounded host-provided context with
    # Python before it may evaluate the project flake. Keep this minimal trusted
    # bootstrap interpreter in Layer 2; the CI devshell still owns test tooling.
    pkgs.python3
    # Browser + computer-use stack. On NixOS these are first-class packages on
    # every arch (unlike Debian/Ubuntu, where chromium is snap-only) — so the
    # image is browser-capable by construction. Mirrors the nfpm hard deps.
    pkgs.chromium # real system browser for OAuth/login surfaces (Electron is blocked there)
    pkgs.sway # nested headless Wayland compositor for the automation browser/desktop
    pkgs.nodejs # Appium / browser-automation runtime
    pkgs.ffmpeg # session recording
    pkgs.grim # screenshots (Wayland)
    pkgs.tesseract # OCR fallback for computer-use
    pkgs.at-spi2-core # accessibility bus for desktop automation
    # Playwright backend for `ah browser run-script` (M0 Phase 1). The
    # driver is the pinned playwright-core library; `.browsers` carries the
    # matching chromium/firefox builds that Playwright auto-locates via
    # PLAYWRIGHT_BROWSERS_PATH (wired in environment.sessionVariables below).
    pkgs.playwright-driver # playwright-core automation library (require('playwright'))
    playwrightBrowsers # pinned chromium/firefox matching the driver revision
    # Interactive bank-login over VNC (login_session_cmd RemoteView branch):
    # wayvnc exports the nested sway session, websockify bridges it to a
    # WebSocket, and novnc serves the browser client on loopback 6080/5900.
    pkgs.wayvnc # VNC server for the wlroots/sway session
    pkgs.novnc # browser-based VNC client assets served for the login flow
    pkgs.python3Packages.websockify # WebSocket proxy bridging noVNC to wayvnc
  ];

  # --------------------------------------------------------------------
  # Browser-automation environment (Playwright backend)
  # --------------------------------------------------------------------
  # Wire `ah browser run-script` to the PLAYWRIGHT backend and point its
  # Node runtime at the Nix-provided browsers, mirroring the devshell
  # (nix/devshell.nix:646-649). We deliberately set only
  # PLAYWRIGHT_BROWSERS_PATH and let Playwright auto-locate its bundled
  # chromium by the revision baked into the pinned playwright-core: the
  # devshell resolves the `chromium-<rev>` dir dynamically at shell entry,
  # but doing that declaratively here (`builtins.readDir` on the browsers
  # store path) would force-build the aarch64-linux browsers derivation at
  # eval time (import-from-derivation) and break `nix eval` on non-linux
  # hosts. Auto-location is IFD-free and stays correct because the driver
  # and its `.browsers` are pinned together by nixpkgs.
  environment.sessionVariables = {
    AH_BROWSER_SCRIPT_BACKEND = "playwright";
    PLAYWRIGHT_BROWSERS_PATH = "${playwrightBrowsers}";
    PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD = "1";
    PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
    PLAYWRIGHT_NODEJS_PATH = "${pkgs.nodejs}/bin/node";
    # `require('playwright')` in browser_playwright_runtime.js resolves
    # against this NODE_PATH alias dir (playwright -> playwright-core).
    NODE_PATH = "${playwrightNodePath}";
  };

  # --------------------------------------------------------------------
  # Enrollment daemon (dormant module enabled here)
  # --------------------------------------------------------------------
  services.agent-harbor.enrollment-daemon = {
    enable = true;
    package = ahPackage;
    stateDir = "/var/lib/ah/enrollment-daemon";
  };

  # Session VMs are already lifecycle-managed by the VM launcher. Do not let
  # the in-VM enrollment daemon self-terminate during long-running reviews.
  systemd.services.ah-enrollment-daemon.serviceConfig.ExecStart = lib.mkForce ''
    ${ahPackage}/bin/ah server enrollment-agent \
      --state-dir /var/lib/ah/enrollment-daemon \
      --idle-shutdown never
  '';

  # --------------------------------------------------------------------
  # SC31 — In-VM AgentHarborFS control-plane daemon.
  #
  # Brings up `agentharborfs-daemon` at boot on
  # `/var/lib/agentharborfs-daemon/agentharborfs.sock` so the in-VM
  # `InVmLocalServices::execute_agent` can spawn the agent process under
  # a copy-on-write AgentHarborFS branch (closes the SC30 "in-VM AgentHarborFS gap").
  # Also enables FUSE kernel-module support + installs the fuse3
  # runtime userland.
  services.agentharborfs-daemon = {
    enable = true;
    package = pkgs.agentharborfs-daemon;
  };

  # AgentHarborFS mounts use `allow_other` so the enrollment daemon and the
  # unprivileged agent can share a branch.  fuse(8) rejects that mount option
  # unless the guest explicitly enables it in /etc/fuse.conf.
  programs.fuse.userAllowOther = true;

  systemd.services.ah-enrollment-daemon.environment.AGENTHARBORFS_INTERPOSE_SOCKET =
    config.services.agentharborfs-daemon.socketPath;

  # The dormant-module's default state dir is
  # `/var/lib/agent-harbor/enrollment-daemon`; the SC27 brief asks for
  # `/var/lib/ah/enrollment-daemon`. The privileged bootstrap oneshot stages
  # the specified `/var/lib/ah/bootstrap.json` handoff into this service-owned
  # tree before the long-lived daemon starts.
  # systemd unit, the bootstrap service, and the bootstrap-carrier
  # binary all agree on the layout.

  systemd.tmpfiles.rules = [
    "d /var/lib/ah                       0700 ah-enroll ah-enroll -"
    "d /var/lib/ah/enrollment-daemon     0700 ah-enroll ah-enroll -"
  ];

  # --------------------------------------------------------------------
  # bootstrap-from-carrier oneshot
  # --------------------------------------------------------------------
  # Mirror of packaging/macos/com.agent-harbor.bootstrap.plist:
  # run `ah server bootstrap-from-carrier` once at first boot, then
  # let `ah-enrollment-daemon` take over. Idempotency comes from the
  # binary itself (it skips if the staged service-owned payload already
  # exists). `/var/lib/ah/bootstrap.json` remains a transient input.
  systemd.services.ah-bootstrap-from-carrier = {
    description = "Agent Harbor first-boot bootstrap pickup";
    documentation = [
      "https://github.com/agent-harbor/agent-harbor"
    ];

    wantedBy = [ "multi-user.target" ];
    after = [
      "cloud-config.service"
      "cloud-init.target"
      "local-fs.target"
    ];
    wants = [
      "cloud-config.service"
      "cloud-init.target"
      "ah-enrollment-daemon.service"
    ];
    before = [ "ah-enrollment-daemon.service" ];

    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${ahPackage}/bin/ah server bootstrap-from-carrier";
      RemainAfterExit = true;
      User = "root";
      Environment = [
        "AH_BOOTSTRAP_JSON_PATH=/var/lib/ah/enrollment-daemon/bootstrap.json"
        "HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime"
        "XDG_DATA_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/share"
        "XDG_STATE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/state"
        "XDG_CACHE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.cache"
      ];

      # Same hardening profile as packaging/systemd/ah-bootstrap.service.
      NoNewPrivileges = true;
      ProtectSystem = "strict";
      # The payload-selected creator home is the destination for the
      # break-glass key. This short-lived root oneshot therefore cannot hide
      # /home; the long-lived enrollment daemon keeps ProtectHome isolation.
      ProtectHome = false;
      PrivateTmp = true;
      ReadWritePaths = [
        # Deleting bootstrap.json modifies /var/lib/ah itself. This access is
        # limited to the privileged oneshot; the daemon keeps its narrower
        # state-directory boundary below.
        "/var/lib/ah"
        "/var/lib/cloud"
      ];

      StandardOutput = "journal";
      StandardError = "journal";
      SyslogIdentifier = "ah-bootstrap";
    };
  };

  # --------------------------------------------------------------------
  # IMDS-leak guard (Cloud-VM-Bootstrap-Wire.md § 6)
  # --------------------------------------------------------------------
  # Every configuration built from this module is a session guest that can
  # reach an instance-metadata service: on a cloud directly, and on a cloud
  # host through QEMU's or pasta's user-mode network or Incus's NAT.
  services.agent-harbor.imds-firewall.enable = lib.mkDefault true;

  # --------------------------------------------------------------------
  # Networking
  # --------------------------------------------------------------------
  networking.useDHCP = lib.mkDefault true;
  networking.firewall.allowedTCPPorts = lib.mkDefault [ 22 ];

  # `boot.isContainer` defaults `networking.useHostResolvConf = true`,
  # which NixOS asserts is incompatible with systemd-resolved (pulled in
  # transitively here). The image runs its own resolver, so drop the
  # host-resolv.conf bind-mount and let resolved own /etc/resolv.conf.
  networking.useHostResolvConf = lib.mkForce false;

  # --------------------------------------------------------------------
  # Sundries
  # --------------------------------------------------------------------
  services.journald.extraConfig = ''
    Storage=volatile
    SystemMaxUse=128M
  '';

  nix.settings = {
    experimental-features = [
      "nix-command"
      "flakes"
    ];
    trusted-users = [
      "root"
      "agent"
    ];
    substituters = [
      "https://cache.nixos.org"
    ];
    trusted-public-keys = [
      "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY="
    ];
    accept-flake-config = true;
  };
}
