# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# M12: NixOS dormant-package module for the Agent Harbor enrollment-daemon.
#
# This module ships the systemd unit, service user, and the three Unix
# groups required by Executor-Enrollment.md §2.3.1 (`ah-enroll`,
# `ah-enroll-admin`, `ah-enroll-client`). It deliberately defaults
# `enable = false` so that simply having `pkgs.ah` (or this module) in
# the system closure does NOT bring up the daemon. Operators activate
# the unit at runtime by either:
#
#   1. Setting `services.agent-harbor.enrollment-daemon.enable = true`
#      in their NixOS configuration and rebuilding, OR
#   2. Running `ah login service enable` once on the host. The unit is
#      installed at a deterministic path
#      (`/etc/systemd/system/ah-enrollment-daemon.service`) so the CLI
#      can find it without searching.
#
# After activation, all enrollment management is runtime-only via
# `ah login` (`--bootstrap-token-file`, `pause`, `resume`, …) and
# `ah logout --enrollment` — operators never have to `nixos-rebuild switch`
# to add or change enrollments.
#
# See specs/Executor-Enrollment.md §2.3.2 for design details.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.enrollment-daemon;

  # The systemd unit name. Keep in lockstep with `ah login service
  # enable`, which calls `systemctl enable ${unitName}` and expects
  # the unit at `/etc/systemd/system/${unitName}`.
  unitName = "ah-enrollment-daemon.service";

  # StateDirectory= paths are relative to /var/lib. Derive it from the
  # configured absolute state path so VM images that use /var/lib/ah do not
  # accidentally expose a second writable enrollment tree.
  stateDirectory =
    let
      path = toString cfg.stateDir;
    in
    if lib.hasPrefix "/var/lib/" path then lib.removePrefix "/var/lib/" path else null;

  # The served workspace directories, as the daemon reads them from
  # AH_EXECUTOR_WORKSPACE_ROOTS (an OS path list).
  workspaceRoots = map toString cfg.workspaceRoots;
  # `ProtectHome = "tmpfs"` hides /home and /root: a served directory there
  # must be bound into the unit's namespace like /home/agent. The `-` prefix
  # tolerates a directory that does not exist yet.
  hiddenByProtectHome =
    path: lib.hasPrefix "/home/" path || path == "/root" || lib.hasPrefix "/root/" path;

  # Self-Hosted-Fleet M3 / §3.2: declarative operator enrollments. Each
  # enrollment's secret file (a bootstrap token, or an API key the install
  # mints a token with) reaches the unit as a systemd credential and is read by
  # the unattended `ah login` run below, never placed on a command line;
  # `--unless-enrolled` makes every later start a no-op for an enrollment that
  # already holds an SVID (with an API key, no mint request either).
  validEnrollmentName = name: builtins.match "[A-Za-z0-9][A-Za-z0-9._-]{0,63}" name != null;
  usesApiKey = enrollment: enrollment.apiKeyFile != null;
  # The credential name (under $CREDENTIALS_DIRECTORY), the source file systemd
  # loads it from, and the `ah login` flag that reads it.
  enrollmentCredential =
    name: enrollment:
    if usesApiKey enrollment then
      {
        id = "api-key-${name}";
        source = enrollment.apiKeyFile;
        flag = "--api-key-file";
      }
    else
      {
        id = "bootstrap-token-${name}";
        source = enrollment.bootstrapTokenFile;
        flag = "--bootstrap-token-file";
      };
  # Enrollments that set neither or both of `bootstrapTokenFile`/`apiKeyFile`.
  ambiguousCredentials = lib.attrNames (
    lib.filterAttrs (
      _: enrollment: (enrollment.bootstrapTokenFile == null) == (enrollment.apiKeyFile == null)
    ) cfg.enrollments
  );
  provisionEnrollments = pkgs.writeShellScript "ah-enrollment-daemon-provision" ''
    set -euo pipefail
    ${lib.concatStringsSep "\n" (
      lib.mapAttrsToList (
        name: enrollment:
        lib.escapeShellArgs (
          [
            "${cfg.package}/bin/ah"
            "login"
            "--state-dir"
            (toString cfg.stateDir)
            "--server"
            enrollment.remoteServer
            "--enrollment"
            name
            "--identity-provider"
            "spiffe"
            "--unless-enrolled"
          ]
          ++ lib.optionals (enrollment.fleetUrl != null) [
            "--fleet-url"
            enrollment.fleetUrl
          ]
          ++ lib.optional enrollment.default "--default"
        )
        + (
          let
            credential = enrollmentCredential name enrollment;
          in
          " ${credential.flag} \"$CREDENTIALS_DIRECTORY\"/${lib.escapeShellArg credential.id}"
        )
      ) cfg.enrollments
    )}
  '';
in
{
  options.services.agent-harbor.enrollment-daemon = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = false;
      example = true;
      description = ''
        Bring up the Agent Harbor enrollment-daemon systemd unit at boot.

        Even when this option is `false` (the default), the module still
        installs the unit file at
        `/etc/systemd/system/ah-enrollment-daemon.service` and provisions
        the service user + the three §2.3.1 groups. The unit's
        `wantedBy = [ ]` so systemd does NOT auto-start it; operators
        opt in by running `ah login service enable` on the host, which
        runs `systemctl enable --now ah-enrollment-daemon.service`. This
        matches the §2.3.2 "dormant package, runtime opt-in" contract.

        Set this option to `true` only when you want the daemon to start
        unconditionally at every boot regardless of `ah login service`.
        The recommended flow for production hosts is to leave this
        `false` and use `ah login service enable` so the activation
        decision is captured in operational state rather than NixOS
        config (matching how Debian / RPM packages work today).
      '';
    };

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.agent-harbor or pkgs.ah;
      defaultText = lib.literalExpression "pkgs.agent-harbor or pkgs.ah";
      description = ''
        Agent Harbor package providing the `ah` binary. The systemd
        unit's `ExecStart` references
        `${"\${cfg.package}"}/bin/ah server enrollment-agent`.
      '';
    };

    stateDir = lib.mkOption {
      type = lib.types.path;
      default = "/var/lib/agent-harbor/enrollment-daemon";
      description = ''
        Persistent state directory for the enrollment-daemon. Holds
        `enrollments.toml`, per-enrollment subdirectories, and the
        SVID material under `<name>/identity.{crt,key}`. The daemon
        chmod/chowns this tree at startup to the §2.3.1 layout
        (`0700 ah-enroll:ah-enroll` for subdirs, `0640
        ah-enroll:ah-enroll-admin` for `enrollments.toml`, etc.).
      '';
    };

    workspaceRoots = lib.mkOption {
      type = lib.types.listOf lib.types.path;
      default = [ ];
      example = [ "/srv/ah-workspaces" ];
      description = ''
        The directories this executor serves hosted session workspaces
        from (Executor-Enrollment.md §6.9, "Workspace roots"): a hosted
        workspace root, and an `ExecuteAgent` cwd, is served only inside
        one of them, and never when it is, is inside, or contains one of
        the daemon's own directories.

        Empty (the default) serves only the home of the account agent
        sessions run as (`/home/agent`) and the daemon's default agent
        workspace — never all of `/home`, which on a multi-user executor
        would let one session's operations reach another user's home.
        When set, it is passed to the daemon as
        `AH_EXECUTOR_WORKSPACE_ROOTS`, which overrides the
        `enrollment.workspace-roots` configuration key, and each directory
        is made writable (and, below `/home` or `/root`, visible) inside
        the unit.
      '';
    };

    sessionRuntime = lib.mkOption {
      type = lib.types.nullOr (
        lib.types.enum [
          "host"
          "guest"
        ]
      );
      default = null;
      example = "guest";
      description = ''
        Where this executor runs the sessions placed on it
        (Executor-Enrollment.md §3.1.1, Batch K2c): `"host"` runs them on
        the host itself, as before; `"guest"` runs each in a guest VM of its
        own and forwards every session-scoped request into it. A guest-mode
        host whose guest runtime is not usable refuses every session and
        never runs one on the host (the QEMU/KVM runtime arrives with Batch
        K2c-2). `null` (the default) leaves the `enrollment.session-runtime`
        configuration key, unset meaning `"host"`. When set, it is passed to
        the daemon as `AH_EXECUTOR_SESSION_RUNTIME`.
      '';
    };

    runtimeDir = lib.mkOption {
      type = lib.types.path;
      default = "/run/agent-harbor";
      description = ''
        Runtime directory for the daemon's Unix-domain sockets
        (control + IPC router). systemd creates this on unit start via
        the `RuntimeDirectory=agent-harbor` directive and tears it
        down on stop. The daemon resolves
        `enrollment-daemon.ctl.sock` and `enrollment-router.sock`
        inside this directory.
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "ah-enroll";
      description = ''
        System user the daemon runs as. The module creates this user
        idempotently (with `isSystemUser = true`) and assigns it the
        `ah-enroll` group as its primary group. Production deployments
        should leave this at the default so the §2.3.1 permission
        plan applies uniformly across packaging targets (Nix, deb,
        rpm).
      '';
    };

    adminGroup = lib.mkOption {
      type = lib.types.str;
      default = "ah-enroll-admin";
      description = ''
        Unix group whose members may write `enrollments.toml` and talk
        to the daemon's control socket (i.e. run the unattended `ah login`,
        `ah login pause`, `resume`, `reload`). The module creates this group
        idempotently.
      '';
    };

    enrollments = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            remoteServer = lib.mkOption {
              type = lib.types.str;
              example = "https://hub.example.test:3001";
              description = "REST URL of the server the bootstrap token is redeemed at.";
            };

            fleetUrl = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              example = "https://192.0.2.10:4433";
              description = ''
                Fleet QUIC URL the executor dials (the `fleet_url` printed by
                `ah executors mint-token`). With `apiKeyFile` and no value
                here, the `fleet_url` of the mint response is used.
              '';
            };

            bootstrapTokenFile = lib.mkOption {
              type = lib.types.nullOr lib.types.path;
              default = null;
              example = "/run/secrets/ah-bootstrap-token";
              description = ''
                File holding a bootstrap token from
                `ah executors mint-token`. It is handed to the unit as a
                systemd credential (so it may be readable by root only) and
                redeemed on the next start. Tokens are single-use and expire
                within 15 minutes, so start the unit soon after placing it.
                Once the enrollment holds an SVID the token is no longer
                used and later starts keep the existing identity; the file
                must still exist (systemd refuses to start a unit whose
                credential source is missing), but its spent content is
                harmless.

                Set exactly one of `bootstrapTokenFile` and `apiKeyFile`. A
                token deployed through a secrets manager has usually expired
                by the time the unit starts; use `apiKeyFile` for that.
              '';
            };

            apiKeyFile = lib.mkOption {
              type = lib.types.nullOr lib.types.path;
              default = null;
              example = "/run/secrets/ah-enroll-api-key";
              description = ''
                File holding a long-lived, revocable API key for
                `remoteServer`, one allowed to mint executor bootstrap tokens
                (the key `ah executors mint-token` authenticates with). It is
                handed to the unit as a systemd credential (so it may be
                readable by root only) and never appears on a command line, in
                the environment or in the Nix store. While the enrollment holds
                no SVID, each start runs
                `ah login --api-key-file … --unless-enrolled`, which
                mints a fresh single-use token for this host (executor id: the
                hostname) and stages it for the daemon to redeem; the minted
                fleet URL is used when `fleetUrl` is null. Once enrolled, later
                starts make no mint request and keep the identity. The file
                must keep existing (systemd refuses to start a unit whose
                credential source is missing); revoke the key on the server to
                stop it from enrolling anything further.

                Set exactly one of `bootstrapTokenFile` and `apiKeyFile`.
              '';
            };

            default = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = "Mark this enrollment as the default for local sessions.";
            };
          };
        }
      );
      default = { };
      example = lib.literalExpression ''
        {
          hub = {
            remoteServer = "https://hub.example.test:3001";
            fleetUrl = "https://192.0.2.10:4433";
            bootstrapTokenFile = "/run/secrets/ah-bootstrap-token";
            default = true;
          };
          # A host deployed later from a secrets manager: a revocable API
          # key mints its own token on first start.
          edge = {
            remoteServer = "https://edge-hub.example.test:3001";
            apiKeyFile = "/run/secrets/ah-enroll-api-key";
          };
        }
      '';
      description = ''
        Declarative operator enrollments (Self-Hosted-Fleet.md §3.2): each
        entry runs `ah login --bootstrap-token-file … --unless-enrolled`
        (or, with `apiKeyFile`, `ah login --api-key-file …
        --unless-enrolled`, which mints the token itself) before the daemon
        starts, so a headless host enrolls with no interactive step and later
        boots leave its identity alone. Enrollments added at runtime with
        the unattended `ah login` are unaffected.
      '';
    };

    clientGroup = lib.mkOption {
      type = lib.types.str;
      default = "ah-enroll-client";
      description = ''
        Unix group whose members may post AHR records to the daemon's
        IPC router socket. Per §2.3.1 this group is separate from the
        admin group so service accounts that only produce telemetry do
        not gain the right to mutate the enrollment registry. The
        module creates this group idempotently.
      '';
    };
  };

  config = {
    assertions = [
      {
        assertion = builtins.all (path: lib.hasPrefix "/" path) workspaceRoots;
        message = "services.agent-harbor.enrollment-daemon.workspaceRoots must be absolute paths";
      }
      {
        assertion = lib.all validEnrollmentName (lib.attrNames cfg.enrollments);
        message = "services.agent-harbor.enrollment-daemon.enrollments: names must match [A-Za-z0-9][A-Za-z0-9._-]{0,63}";
      }
      {
        assertion = ambiguousCredentials == [ ];
        message = "services.agent-harbor.enrollment-daemon.enrollments: set exactly one of bootstrapTokenFile and apiKeyFile for each enrollment (offending: ${lib.concatStringsSep ", " ambiguousCredentials})";
      }
      {
        assertion = lib.length (lib.filter (e: e.default) (lib.attrValues cfg.enrollments)) <= 1;
        message = "services.agent-harbor.enrollment-daemon.enrollments: at most one enrollment can be the default";
      }
    ];

    # Always provision the user + groups, even when `enable = false`,
    # so the dormant-package contract holds: `ah login service enable`
    # can succeed without first running `nixos-rebuild switch`.
    users.users.${cfg.user} = {
      isSystemUser = true;
      group = cfg.user;
      extraGroups = [
        cfg.adminGroup
        cfg.clientGroup
      ];
      description = "Agent Harbor enrollment-daemon service user";
      home = cfg.stateDir;
      createHome = false;
      shell = "/sbin/nologin";
    };

    users.groups.${cfg.user} = { };
    users.groups.${cfg.adminGroup} = { };
    users.groups.${cfg.clientGroup} = { };

    # The account agent sessions run as (Executor-Enrollment.md §2.3.3):
    # the daemon's own account never is one, and the unit below already
    # binds and writes `/home/agent` for it. Without it (and without
    # `agent-session-user`), the daemon falls back on inferring each
    # workspace's owner and refuses the session when that is itself or
    # root. `mkDefault` so an image that provisions `agent` with its own
    # uid, shell and groups (ah-linux-nixos-base.nix) keeps them.
    users.users.agent = {
      isSystemUser = lib.mkDefault true;
      group = lib.mkDefault "agent";
      home = lib.mkDefault "/home/agent";
      createHome = lib.mkDefault true;
      description = lib.mkDefault "Agent Harbor agent session user";
      extraGroups = [ cfg.clientGroup ];
    };
    users.groups.agent = { };

    # Make the `ah` binary available system-wide so `ah login service
    # enable` and the admin/client CLI flows resolve without operators
    # having to opt into a separate `environment.systemPackages` entry.
    environment.systemPackages = [ cfg.package ];

    # Ensure the state-dir root exists before the daemon starts. The
    # daemon itself owns the layout under it (per-enrollment subdirs,
    # identity material, etc.); tmpfiles only guarantees the root.
    systemd.tmpfiles.rules = [
      "d ${cfg.stateDir} 0750 ${cfg.user} ${cfg.user} -"
    ];

    # Install the systemd unit at the deterministic path
    # `/etc/systemd/system/ah-enrollment-daemon.service` so the
    # `ah login service enable` CLI can find it without searching.
    # `wantedBy` is intentionally `[ ]` so `systemctl enable` is the
    # explicit opt-in; if the user flipped `cfg.enable = true` we add
    # `multi-user.target` so a `nixos-rebuild switch` brings the unit up.
    security.sudo.extraConfig = ''
      Defaults:${cfg.user} env_keep += "PATH PWD NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTHARBORFS_INTERPOSE_SOCKET AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"
      ${cfg.user} ALL=(root) NOPASSWD: SETENV: ${cfg.package}/bin/ah --log-file /dev/null server drop-privs-exec *
      ${cfg.user} ALL=(root) NOPASSWD: SETENV: /run/current-system/sw/bin/ah --log-file /dev/null server drop-privs-exec *
      ${cfg.user} ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *
    '';

    systemd.services.ah-enrollment-daemon = {
      description = "Agent Harbor enrollment-daemon";
      documentation = [
        "https://github.com/agent-harbor/agent-harbor"
      ];

      # Dormant by default. `ah login service enable` flips this at
      # runtime via `systemctl enable --now ah-enrollment-daemon`.
      wantedBy = lib.optional cfg.enable "multi-user.target";

      # An `apiKeyFile` enrollment mints its token over the network in
      # ExecStartPre, so wait for the network to be up rather than merely
      # configured.
      after = [
        "network.target"
      ]
      ++ lib.optional (lib.any usesApiKey (lib.attrValues cfg.enrollments)) "network-online.target";
      wants = [ "network-online.target" ];

      # Prepend runtime user/profile locations to the NixOS-generated service
      # PATH. Defining `environment.PATH` directly conflicts with the systemd
      # module's derived PATH when the default service path is enabled.
      path = lib.mkBefore [
        "/usr/local"
        "/home/agent/.nix-profile"
        "/home/agent/.local"
        "/nix/var/nix/profiles/default"
        "/run/wrappers"
        "/run/current-system/sw"
        "/"
        "/usr"
      ];

      serviceConfig = {
        Type = "simple";
        ExecStart = ''
          ${cfg.package}/bin/ah server enrollment-agent \
            --state-dir ${cfg.stateDir}
        '';

        # Declarative enrollments (see `enrollments`): stage each token (given,
        # or minted with the enrollment's API key) before the daemon starts so
        # its first reconcile redeems it.
        ExecStartPre = lib.mkIf (cfg.enrollments != { }) [ provisionEnrollments ];
        LoadCredential = lib.mapAttrsToList (
          name: enrollment:
          let
            credential = enrollmentCredential name enrollment;
          in
          "${credential.id}:${toString credential.source}"
        ) cfg.enrollments;

        User = cfg.user;
        Group = cfg.user;
        SupplementaryGroups = [
          cfg.adminGroup
          cfg.clientGroup
        ];

        # Systemd-managed runtime tree. `RuntimeDirectory=agent-harbor`
        # creates `/run/agent-harbor` on start and removes it on stop.
        RuntimeDirectory = "agent-harbor";
        RuntimeDirectoryMode = "0755";

        # For /var/lib-backed configurations systemd creates exactly
        # cfg.stateDir and makes that tree writable under ProtectSystem=strict.
        # Other absolute paths are created by the tmpfiles rule and opened only
        # by the explicit ReadWritePaths entry below.
        StateDirectory = stateDirectory;
        StateDirectoryMode = "0750";

        WorkingDirectory = cfg.stateDir;

        Restart = "always";
        RestartSec = 2;

        # Security hardening (matches the access-point module's
        # baseline; tuned for a long-lived network daemon that needs
        # outbound QUIC connections but no host filesystem access
        # beyond its state + runtime dirs).
        # The daemon normally runs as ah-enroll, but in-VM ExecuteAgent
        # needs a narrowly scoped sudoers bridge to run
        # `ah server drop-privs-exec` as root before that helper
        # immediately drops to the unprivileged `agent` user. Setting
        # NoNewPrivileges=true would neuter sudo's setuid transition and
        # make VM sessions fail before the agent starts.
        NoNewPrivileges = false;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectSystem = "strict";
        # `ExecuteAgent` runs through this service and must be able to
        # install scoped credentials, prompt files, and agent state under the
        # dedicated `/home/agent` tree. `ProtectHome=true` makes `/home`
        # inaccessible to the sudo/drop-privs child too; `tmpfs` keeps the
        # rest of /home, /root, and /run/user hidden while `BindPaths` exposes
        # only the agent execution home.
        ProtectHome = "tmpfs";
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        ProtectClock = true;
        ProtectHostname = true;

        ReadWritePaths = [
          cfg.stateDir
          "/home/agent"
        ]
        ++ map (path: "-" + path) workspaceRoots;
        BindPaths = [
          "/home/agent"
        ]
        ++ map (path: "-" + path) (builtins.filter hiddenByProtectHome workspaceRoots);

        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];

        SystemCallFilter = [
          "@system-service"
          "@chown"
          "~@resources"
        ];
        SystemCallErrorNumber = "EPERM";

        # The daemon applies the M11 socket/state ownership plan itself:
        # control socket -> ah-enroll-admin, router socket ->
        # ah-enroll-client. In hardened systemd services an
        # unprivileged same-owner chgrp can still fail under the empty
        # capability set observed in VM guests, so keep CAP_CHOWN ambient
        # for those ownership changes. The bounded sudo bridge used by
        # ExecuteAgent also needs CAP_SETUID/CAP_SETGID available to the
        # setuid-root sudo child; without them sudo fails before it can run
        # the tightly scoped drop-privs-exec helper. CAP_DAC_OVERRIDE is
        # likewise bounded for that short-lived sudo/drop-privs child so it
        # can enter the agent-owned 0700 home before immediately dropping to
        # the `agent` uid. Do not make those privileges ambient on the
        # long-lived daemon process.
        CapabilityBoundingSet = [
          "CAP_CHOWN"
          "CAP_DAC_OVERRIDE"
          "CAP_SETUID"
          "CAP_SETGID"
        ];
        AmbientCapabilities = [ "CAP_CHOWN" ];

        LimitNOFILE = 65536;
        TasksMax = 4096;

        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "ah-enrollment-daemon";
      };

      environment = {
        RUST_LOG = lib.mkDefault "info,ah_cli=debug";
        # Pin the runtime directory so the daemon's path resolver picks
        # the systemd-managed `/run/agent-harbor` instead of the
        # per-user `$XDG_RUNTIME_DIR` fallback. The daemon honors
        # `XDG_RUNTIME_DIR`; setting it here keeps the dormant unit and
        # the `ah login service enable` flow aligned without having to
        # pass an explicit `--control-socket` flag.
        XDG_RUNTIME_DIR = cfg.runtimeDir;
        # The account this unit runs the daemon as, so the daemon knows it is
        # the service and never a user's own daemon, which runs agent
        # sessions as itself, even when `user` is not `ah-enroll`
        # (Executor-Enrollment.md §2.3.3).
        AH_ENROLLMENT_SERVICE_USER = cfg.user;
      }
      // lib.optionalAttrs (cfg.sessionRuntime != null) {
        # Where sessions run (`sessionRuntime`, Batch K2c).
        AH_EXECUTOR_SESSION_RUNTIME = cfg.sessionRuntime;
      }
      // lib.optionalAttrs (workspaceRoots != [ ]) {
        # The served workspace directories (`workspaceRoots`).
        AH_EXECUTOR_WORKSPACE_ROOTS = lib.concatStringsSep ":" workspaceRoots;
      };
    };
  };
}
