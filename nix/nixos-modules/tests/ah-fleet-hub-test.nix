# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Self-Hosted-Fleet M3: NixOS VM test of the OSS fleet hub and declarative
# executor enrollment (nixos_test_fleet_hub_declarative_enrollment).
#
# Two machines on one test VLAN, each also given an address from the
# documentation range (RFC 5737) so the hub is addressed by IP exactly as an
# operator who has no DNS would:
#
# * `hub` runs `services.agent-harbor.fleet-hub` — REST on 0.0.0.0, the fleet
#   QUIC listener on 0.0.0.0, a named API key delivered as a systemd
#   credential, and the durable identity generated on first start.
# * `executor` runs `services.agent-harbor.enrollment-daemon` with one
#   `enrollments.<name>.bootstrapTokenFile` entry.
#
# The script mints a bootstrap token on the hub with the named key, places it
# on the executor and starts the daemon: the unit's ExecStartPre runs
# `ah login --bootstrap-token-file … --unless-enrolled` and the daemon
# redeems the token and connects over QUIC. The executor verifies the hub's
# certificate against the hub's IP (no verification bypass exists), which only works
# because the fleet certificate carries the gateway URL's IP as a SAN. Then:
#
# * the hub is restarted (`systemctl restart`, i.e. SIGTERM): the identity
#   files are unchanged and the SAME daemon process reconnects on the SVID it
#   was issued (no re-enrollment);
# * the daemon is restarted: `--unless-enrolled` leaves the identity alone.
#
# Run it against a locally built `ah` with `just test-nixos-fleet-hub`, or
# against the packaged one with
# `nix build .#checks.x86_64-linux.ah-fleet-hub-test`.

{
  repo ? ../../..,
  system ? builtins.currentSystem,
  pkgs ? (builtins.getFlake "git+file://${toString repo}").inputs.nixpkgs.legacyPackages.${system},
  # A locally built `ah` executable (tests/nix-nixos-fleet-hub/run-fleet-hub-test.sh)…
  ahBinary ? null,
  # … or a package providing bin/ah (the flake check).
  ahPackage ? null,
  # Store paths of the shared libraries `ahBinary` links against.
  runtimeLibraryPath ? [ ],
}:

let
  lib = pkgs.lib;

  hubAddress = "192.0.2.10";
  executorAddress = "192.0.2.20";
  restPort = 3001;
  fleetPort = 4433;

  # Committed test data, never a production value.
  operatorApiKey = "sk-fleet-hub-vm-test-operator-key-0001";
  operatorKeyFile = "/etc/ah-fleet-hub-test/operator.key";
  # The shared key (`apiKeyFile`, the server's AH_API_KEY_FILE), root-only
  # like the named one. It reaches the unit as a root-owned LoadCredential=
  # file, which the server refuses as a key file; the module must hand the
  # server a copy the unit's user owns.
  sharedApiKey = "sk-fleet-hub-vm-test-shared-key-0001";
  sharedKeyFile = "/etc/ah-fleet-hub-test/shared.key";
  tokenFile = "/var/lib/ah-fleet-hub-test/bootstrap-token";

  hubState = "/var/lib/agent-harbor-hub";
  hubDb = "${hubState}/daemon.sqlite";
  identityFiles = [
    "${hubState}/identity/executor-ca.crt"
    "${hubState}/identity/executor-ca.key"
    "${hubState}/identity/token-signing.key"
  ];

  ahPkg = import ./ah-vm-test-package.nix {
    inherit
      pkgs
      ahPackage
      ahBinary
      runtimeLibraryPath
      ;
    testName = "fleet-hub-test";
  };

  documentationAddress = address: {
    networking.interfaces.eth1.ipv4.addresses = [
      {
        inherit address;
        prefixLength = 24;
      }
    ];
  };
in
pkgs.testers.runNixOSTest {
  name = "ah-fleet-hub-test";

  nodes = {
    hub =
      { ... }:
      {
        imports = [
          ../ah-fleet-hub.nix
          (documentationAddress hubAddress)
        ];
        virtualisation.memorySize = 2048;
        environment.systemPackages = [
          pkgs.curl
          pkgs.jq
          pkgs.sqlite
        ];
        # Root-only, as a secret manager would provision it; the unit reads it
        # through LoadCredential=.
        environment.etc."ah-fleet-hub-test/operator.key" = {
          text = operatorApiKey;
          mode = "0400";
        };
        environment.etc."ah-fleet-hub-test/shared.key" = {
          text = sharedApiKey;
          mode = "0400";
        };
        services.agent-harbor.fleet-hub = {
          enable = true;
          package = ahPkg;
          rest.host = "0.0.0.0";
          rest.port = restPort;
          fleet.listen = "0.0.0.0:${toString fleetPort}";
          gatewayUrl = "https://${hubAddress}:${toString fleetPort}";
          apiKeyFile = sharedKeyFile;
          apiKeyFiles.operator = operatorKeyFile;
          openFirewall = true;
        };
      };

    executor =
      { ... }:
      {
        imports = [
          ../ah-enrollment-daemon.nix
          (documentationAddress executorAddress)
        ];
        virtualisation.memorySize = 2048;
        # The daemon unit bind-mounts the agent execution home.
        systemd.tmpfiles.rules = [
          "d /home/agent 0755 root root -"
          "d /var/lib/ah-fleet-hub-test 0700 root root -"
        ];
        services.agent-harbor.enrollment-daemon = {
          # Started by the test once the token is in place.
          enable = false;
          package = ahPkg;
          enrollments.hub = {
            remoteServer = "http://${hubAddress}:${toString restPort}";
            fleetUrl = "https://${hubAddress}:${toString fleetPort}";
            bootstrapTokenFile = tokenFile;
            default = true;
          };
        };
      };
  };

  testScript = ''
    import json
    import shlex

    REST = "http://127.0.0.1:${toString restPort}"
    KEY_HEADER = "Authorization: ApiKey $(cat ${operatorKeyFile})"
    SHARED_KEY_HEADER = "Authorization: ApiKey $(cat ${sharedKeyFile})"
    IDENTITY = ${builtins.toJSON identityFiles}

    def gateway_row():
        """(serial, epoch) of the executor's gateway lease, or None."""
        out = hub.succeed(
            "sqlite3 -json ${hubDb} "
            + shlex.quote(
                "SELECT svid_serial, epoch FROM executor_gateways "
                "WHERE owner_node IS NOT NULL AND svid_serial IS NOT NULL"
            )
            + " || true"
        ).strip()
        rows = json.loads(out) if out else []
        assert len(rows) <= 1, f"expected one executor, got {rows}"
        return (rows[0]["svid_serial"], rows[0]["epoch"]) if rows else None

    def wait_for_connection(serial, after_epoch):
        """Wait for a lease newer than after_epoch (on `serial` if given)."""
        found = {}

        def connected(_):
            row = gateway_row()
            if row is None or row[1] <= after_epoch:
                return False
            if serial is not None and row[0] != serial:
                return False
            found["row"] = row
            return True

        retry(connected, timeout_seconds=600)
        return found["row"]

    def issued_svids():
        return int(hub.succeed(
            "sqlite3 ${hubDb} 'SELECT COUNT(*) FROM issued_svids WHERE revoked_at IS NULL'"
        ).strip())

    def identity_digest():
        return hub.succeed("sha256sum " + " ".join(IDENTITY))

    start_all()

    with subtest("the hub starts and generates its durable identity privately"):
        hub.wait_for_unit("ah-fleet-hub.service")
        hub.wait_until_succeeds(f"curl -fsS {REST}/api/v1/healthz", timeout=600)
        for path in IDENTITY:
            mode = hub.succeed(f"stat -c %a {path}").strip()
            assert mode == "600", f"{path} has mode {mode}"
        digest = identity_digest()

    with subtest("the REST API requires a key and accepts the named one"):
        hub.fail(f"curl -fsS {REST}/api/v1/executors")
        hub.succeed(f'curl -fsS -H "{KEY_HEADER}" {REST}/api/v1/executors')
        # The server refuses a named key directory or key file that is not
        # its user's alone (Self-Hosted-Fleet.md section 3.3), so the hub
        # having started is itself the check; this names what it accepted.
        keys_dir = hub.succeed(
            "stat -c '%U %a' /run/agent-harbor-hub/api-keys"
        ).strip()
        assert keys_dir == "ah-hub 700", f"named key directory is {keys_dir}"
        named_key = hub.succeed(
            "stat -c '%U %a' /run/agent-harbor-hub/api-keys/operator"
        ).strip()
        assert named_key == "ah-hub 600", f"named key file is {named_key}"

    with subtest("the shared key, a root-owned credential, is accepted"):
        hub.succeed(f'curl -fsS -H "{SHARED_KEY_HEADER}" {REST}/api/v1/executors')
        hub.fail(
            f'curl -fsS -H "Authorization: ApiKey sk-not-a-configured-key" {REST}/api/v1/executors'
        )
        # What the server reads is the unit user's own private copy.
        owner_mode = hub.succeed(
            "stat -c '%U %a' /run/agent-harbor-hub/api-key"
        ).strip()
        assert owner_mode == "ah-hub 600", f"shared key copy is {owner_mode}"

    with subtest("a bootstrap token minted on the hub enrolls the executor declaratively"):
        # The token travels through the driver's shared directory, so it never
        # appears on a (logged) command line.
        hub.succeed(
            "umask 077; "
            + f'curl -fsS -X POST -H "{KEY_HEADER}" -H "Content-Type: application/json" '
            + "-d '{\"executor_id\": \"vm-executor\", \"expires_in_seconds\": 900}' "
            + f"{REST}/api/v1/executors/bootstrap-token "
            + "| jq -er .bootstrap_token > /tmp/shared/bootstrap-token"
        )
        executor.succeed(
            "install -m 0600 /tmp/shared/bootstrap-token ${tokenFile} "
            + "&& rm /tmp/shared/bootstrap-token"
        )
        executor.succeed("systemctl start ah-enrollment-daemon.service")
        executor.wait_for_unit("ah-enrollment-daemon.service")
        serial, epoch = wait_for_connection(None, 0)
        assert issued_svids() == 1
        daemon_pid = executor.succeed(
            "systemctl show -P MainPID ah-enrollment-daemon.service"
        ).strip()

    with subtest("a hub restart keeps the identity and the executor reconnects on its SVID"):
        hub.succeed("systemctl restart ah-fleet-hub.service")
        hub.wait_for_unit("ah-fleet-hub.service")
        assert identity_digest() == digest, "the durable identity changed on restart"
        serial2, epoch = wait_for_connection(serial, epoch)
        assert serial2 == serial
        assert issued_svids() == 1, "the executor re-enrolled"
        assert executor.succeed(
            "systemctl show -P MainPID ah-enrollment-daemon.service"
        ).strip() == daemon_pid, "the enrollment daemon was restarted"

    with subtest("restarting the daemon keeps its enrollment (--unless-enrolled)"):
        executor.succeed("systemctl restart ah-enrollment-daemon.service")
        executor.wait_for_unit("ah-enrollment-daemon.service")
        executor.wait_until_succeeds(
            "journalctl -u ah-enrollment-daemon.service "
            + "| grep -q \"enrollment 'hub' already holds an identity; left unchanged\"",
            timeout=120,
        )
        serial3, _ = wait_for_connection(serial, epoch)
        assert serial3 == serial
        assert issued_svids() == 1, "the executor re-enrolled"
  '';
}
