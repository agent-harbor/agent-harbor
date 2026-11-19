# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test of the fleet hub's appliance mode (One-Click-Cloud-Launchers M1;
# specs/One-Click-Cloud-Launchers.md § Appliance Architecture & Persistent
# Volume Layout). The evaluation test (ah-fleet-hub-volume-eval-test.nix)
# checks how the module renders; this one boots it on a real systemd with the
# real `ah` binary and checks what the units do.
#
# Three machines:
#
# * `hub` has `dataVolume.enable` with `dataVolume.device = "/dev/vdb"`, a
#   second virtual disk the NixOS test driver attaches (emptyDiskImages) and
#   the system formats on first mount (`autoFormat`), exactly as a blank cloud
#   volume is attached. The test asserts, on the booted system:
#     - the mount is a mountpoint of its own, `nosuid,nodev`;
#     - the /var/lib/ah hierarchy exists with the specified owners and modes;
#     - the units carry RequiresMountsFor=/var/lib/ah;
#     - `ah-hub-first-boot` generated the bootstrap token: only the SHA-256
#       hash of its secret is on the volume, the plaintext is on tmpfs and in
#       no file of the volume or journal;
#     - the hub answers, a wrong token is refused (401), the right one
#       redeems once (200 with the durable key) and a replay is 410 Gone, and
#       redemption unlinks the plaintext and the verifier;
#     - the SQLite snapshot service writes a zstd snapshot that decompresses
#       to a database passing `PRAGMA integrity_check`.
# * `pghub` is the `postgresql` database profile on its own blank volume
#   (`database.backend = "postgresql"`): PostgreSQL 16 stores its cluster under
#   /var/lib/ah/postgresql/16, the hub runs in the explicitly selected
#   single-owner PostgreSQL mode (`AH_HUB_POSTGRES_URL`, the local socket with
#   peer authentication as the hub's own `ah` role), and the test checks that
#   the hub's state is in that PostgreSQL: the migrated schema is there as
#   seen over the same peer connection, a REST write lands in it, the bootstrap
#   token redeems once (200, then 410, wrong 401) and the owner key
#   authenticates, and all of it survives a hub restart. The routing store
#   (`/api/v1/notification-routes`) is in that PostgreSQL too: a route created
#   and patched over REST is a row there, survives a restart and is deleted
#   from there, while the hub's per-host SQLite file holds no route. So is
#   the notification inbox (`/api/v1/notifications`): an item published over
#   REST and acknowledged is a row of `notifications` and
#   `notification_deliveries` there, survives a restart, and the per-host
#   SQLite file holds no inbox row.
# * `tlshub` and `tlsclient` are the internal-CA TLS mode
#   (`tls.enable`, no domain: One-Click-Cloud-Launchers M2) on a blank volume.
#   The hub's first boot creates the root CA and a server certificate for the
#   machine's address (`ah-hub-tls-internal.service`), nginx serves it on 443
#   and redirects port 80 with 308, and the bootstrap token ends in the root's
#   SHA-256 SPKI fingerprint, which the test recomputes with openssl. From the
#   second machine, a client with the system roots refuses the endpoint, curl
#   with the saved root succeeds, and the real `ah login --server https://<ip>
#   --bootstrap-token ...` pins the root, stores it under
#   `~/.config/agent-harbor/certs/` and references it from the catalog entry.
# * `rootvol` has `dataVolume.enable` but no volume: /var/lib/ah is a plain
#   directory of the root file system. The hub must refuse to start and must
#   leave no state there.
#
# No mocks: the real `ah` binary, systemd, ext4, SQLite and zstd. The only
# test-only values are the machine layout and the committed fake device name.
#
# Run it against a locally built `ah` with `just test-nixos-fleet-hub-volume`,
# or against the packaged one with
# `nix build .#checks.x86_64-linux.ah-fleet-hub-volume-test`.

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
  restPort = 3001;
  volume = "/var/lib/ah";

  ahPkg = import ./ah-vm-test-package.nix {
    inherit
      pkgs
      ahPackage
      ahBinary
      runtimeLibraryPath
      ;
    testName = "fleet-hub-volume-test";
  };

  # (directory, mode) of the hierarchy, as specs/One-Click-Cloud-Launchers.md
  # § Directory Hierarchy lists it.
  hierarchy = [
    [
      ""
      "700"
    ]
    [
      "config"
      "700"
    ]
    [
      "identity"
      "700"
    ]
    [
      "identity/tls-internal"
      "700"
    ]
    [
      "bootstrap"
      "700"
    ]
    [
      "api-keys"
      "700"
    ]
    [
      "db"
      "700"
    ]
    [
      "db/backups"
      "700"
    ]
    [
      "recordings"
      "750"
    ]
    [
      "vault"
      "700"
    ]
    [
      "vault/blobs"
      "700"
    ]
    [
      "acme"
      "700"
    ]
  ];

  hubModule = {
    imports = [ ../ah-fleet-hub.nix ];
    virtualisation.memorySize = 2048;
    environment.systemPackages = [
      pkgs.curl
      pkgs.jq
      pkgs.sqlite
      pkgs.zstd
    ];
    services.agent-harbor.fleet-hub = {
      enable = true;
      package = ahPkg;
      rest.port = restPort;
      # Executors dial this; nothing connects in this test.
      gatewayUrl = "https://hub.example.test:4433";
    };
  };
in
pkgs.testers.runNixOSTest {
  name = "ah-fleet-hub-volume-test";

  nodes = {
    hub =
      { ... }:
      {
        imports = [ hubModule ];
        # A blank second disk: /dev/vdb, formatted on first mount.
        virtualisation.emptyDiskImages = [ 512 ];
        services.agent-harbor.fleet-hub.dataVolume = {
          enable = true;
          device = "/dev/vdb";
        };
        # The test VM framework replaces `fileSystems` wholesale
        # (qemu-vm.nix: mkVMOverride of `virtualisation.fileSystems`), so the
        # mount the module declares from `dataVolume.device` never reaches the
        # booted VM. It is declared again here, identically (the module's own
        # rendering is asserted by ah-fleet-hub-volume-eval-test.nix), plus
        # `autoFormat` to format the blank disk on first mount.
        virtualisation.fileSystems.${volume} = {
          device = "/dev/vdb";
          fsType = "ext4";
          options = [
            "nosuid"
            "nodev"
          ];
          autoFormat = true;
        };
      };

    pghub =
      { config, lib, ... }:
      {
        imports = [ hubModule ];
        virtualisation.memorySize = lib.mkForce 3072;
        virtualisation.emptyDiskImages = [ 1024 ];
        environment.systemPackages = [ config.services.postgresql.package ];
        # The profile's defaults are sized for the specified >= 8 GiB hosts
        # (4 GB shared_buffers); this VM has 3 GiB, so only the memory sizing is
        # lowered. Everything else is the shipped configuration.
        services.agent-harbor.postgresql.database = {
          sharedBuffers = "128MB";
          effectiveCacheSize = "512MB";
          maxConnections = 100;
        };
        services.agent-harbor.fleet-hub = {
          dataVolume = {
            enable = true;
            device = "/dev/vdb";
          };
          database.backend = "postgresql";
        };
        virtualisation.fileSystems.${volume} = {
          device = "/dev/vdb";
          fsType = "ext4";
          options = [
            "nosuid"
            "nodev"
          ];
          autoFormat = true;
        };
      };

    # The internal-CA TLS mode: the hub behind nginx on its own address.
    tlshub =
      { ... }:
      {
        imports = [ hubModule ];
        virtualisation.emptyDiskImages = [ 512 ];
        environment.systemPackages = [ pkgs.openssl ];
        services.agent-harbor.fleet-hub = {
          dataVolume = {
            enable = true;
            device = "/dev/vdb";
          };
          # No domain and no certificate: the internal CA is selected.
          tls.enable = true;
        };
        virtualisation.fileSystems.${volume} = {
          device = "/dev/vdb";
          fsType = "ext4";
          options = [
            "nosuid"
            "nodev"
          ];
          autoFormat = true;
        };
      };

    # A workstation: the real `ah`, nothing else.
    tlsclient =
      { ... }:
      {
        environment.systemPackages = [
          ahPkg
          pkgs.curl
          pkgs.openssl
          pkgs.jq
        ];
      };

    rootvol =
      { ... }:
      {
        imports = [ hubModule ];
        # No device and no mount: the volume "failed to attach".
        services.agent-harbor.fleet-hub.dataVolume.enable = true;
      };
  };

  testScript =
    { nodes, ... }:
    ''
      import json

      TLS_IP = "${nodes.tlshub.networking.primaryIPAddress}"
      TLS_DIR = "${volume}" + "/identity/tls-internal"

      REST = "http://127.0.0.1:${toString restPort}"
      VOL = "${volume}"
      HIERARCHY = ${builtins.toJSON hierarchy}
      TOKEN_FILE = "/run/ah-bootstrap/initial-token"
      HASH_FILE = VOL + "/bootstrap/bootstrap-token.hash"

      def redeem(machine, token):
          """HTTP status and body of the redemption endpoint."""
          body = json.dumps({"bootstrap_token": token, "device_name": "vm-test"})
          out = machine.succeed(
              "curl -sS -o /tmp/redeem.json -w '%{http_code}' -X POST "
              "-H 'Content-Type: application/json' "
              f"-d '{body}' {REST}/api/v1/auth/bootstrap-token/redeem"
          )
          return int(out), machine.succeed("cat /tmp/redeem.json")

      start_all()

      with subtest("the data volume is a mount of its own, nosuid,nodev"):
          hub.wait_for_unit("multi-user.target")
          hub.succeed(f"mountpoint -q {VOL}")
          hub.succeed(f"findmnt -no SOURCE {VOL} | grep -qx /dev/vdb")
          opts = hub.succeed(f"findmnt -no OPTIONS {VOL}").strip().split(",")
          assert "nosuid" in opts and "nodev" in opts, opts
          assert hub.succeed(f"findmnt -no FSTYPE {VOL}").strip() == "ext4"

      with subtest("the units are ordered after the mount"):
          for unit in ["ah-fleet-hub", "ah-hub-first-boot", "ah-hub-sqlite-backup"]:
              required = hub.succeed(
                  f"systemctl show -p RequiresMountsFor --value {unit}.service"
              ).split()
              assert VOL in required, (unit, required)
          # Systemd turned it into a dependency on the mount unit.
          hub.succeed("systemctl show -p Requires --value ah-fleet-hub.service | grep -q var-lib-ah.mount")

      with subtest("the first boot generated the bootstrap token"):
          hub.wait_for_unit("ah-hub-first-boot.service")
          hub.wait_for_unit("ah-fleet-hub.service")
          hub.wait_until_succeeds(f"curl -fsS {REST}/api/v1/healthz", timeout=600)
          # The unit stays active after its one run, and ran before the hub.
          assert hub.succeed("systemctl show -p ActiveState --value ah-hub-first-boot.service").strip() == "active"
          assert hub.succeed("systemctl show -p SubState --value ah-hub-first-boot.service").strip() == "exited"

      with subtest("the volume's hierarchy has the specified owners and modes"):
          for sub, mode in HIERARCHY:
              path = VOL + ("/" + sub if sub else "")
              got = hub.succeed(f"stat -c '%a %U:%G' {path}").strip()
              assert got == f"{mode} ah:ah", (path, got)

      with subtest("only the SHA-256 verifier of the token is on the volume"):
          token = hub.succeed(f"cat {TOKEN_FILE}").strip()
          assert token.startswith("bootstrap_v1_"), "unexpected token shape"
          secret = token[len("bootstrap_v1_"):]
          assert hub.succeed(f"stat -c '%a %U' {TOKEN_FILE}").strip() == "600 ah"
          assert hub.succeed("findmnt -no FSTYPE -T " + TOKEN_FILE).strip() == "tmpfs"
          assert hub.succeed(f"stat -c %a {HASH_FILE}").strip() == "600"
          digest = hub.succeed(f"printf %s '{secret}' | sha256sum | cut -d' ' -f1").strip()
          assert hub.succeed(f"cat {HASH_FILE}").strip() == digest, "verifier is not SHA-256 of the secret"
          # Neither the token nor its secret is in any file of the volume or in the journal.
          hub.fail(f"grep -rFl '{secret}' {VOL}")
          hub.fail(f"journalctl --no-pager | grep -F '{secret}'")

      with subtest("redemption works once, a replay is 410, a wrong token 401"):
          status, _ = redeem(hub, "bootstrap_v1_" + "x" * len(secret))
          assert status == 401, status
          status, body = redeem(hub, token)
          assert status == 200, (status, body)
          reply = json.loads(body)
          assert reply["api_key"].startswith("ahk_"), "no durable owner key in the reply"
          key = reply["api_key"]
          status, body = redeem(hub, token)
          assert status == 410, (status, body)
          # Redemption shredded the plaintext and the verifier, and kept only
          # the hash of the owner's key.
          hub.fail(f"test -e {TOKEN_FILE}")
          hub.fail(f"test -e {HASH_FILE}")
          hub.succeed(f"test -s {VOL}/api-keys/owner.hash")
          hub.fail(f"grep -rFl '{key}' {VOL}")

      with subtest("the SQLite snapshot service writes a valid zstd snapshot"):
          hub.succeed(f"test -f {VOL}/db/daemon.sqlite")
          hub.succeed("systemctl start ah-hub-sqlite-backup.service")
          snapshots = hub.succeed(f"ls {VOL}/db/backups").split()
          assert len(snapshots) == 1 and snapshots[0].endswith(".sqlite.zst"), snapshots
          snap = f"{VOL}/db/backups/{snapshots[0]}"
          assert hub.succeed(f"stat -c '%a %U' {snap}").strip() == "600 ah"
          hub.succeed(f"zstd -t {snap}")
          hub.succeed(f"zstd -dc {snap} > /tmp/restored.sqlite")
          assert hub.succeed("sqlite3 /tmp/restored.sqlite 'PRAGMA integrity_check'").strip() == "ok"
          tables = int(hub.succeed("sqlite3 /tmp/restored.sqlite 'SELECT COUNT(*) FROM sqlite_master'").strip())
          assert tables > 0, "the snapshot holds no schema"
          # The live database was not disturbed and the hub still serves.
          hub.succeed(f"curl -fsS {REST}/api/v1/healthz")

      with subtest("state survives a hub restart and the token is not minted again"):
          hub.succeed("systemctl restart ah-fleet-hub.service")
          hub.wait_until_succeeds(f"curl -fsS {REST}/api/v1/healthz", timeout=600)
          hub.fail(f"test -e {TOKEN_FILE}")
          hub.fail(f"test -e {HASH_FILE}")
          # The state written before the restart is still on the volume, and a
          # replay of the already redeemed token is still refused.
          hub.succeed(f"test -s {VOL}/api-keys/owner.hash")
          hub.succeed(f"test -f {VOL}/db/daemon.sqlite")
          status, body = redeem(hub, token)
          assert status == 410, (status, body)

      # ---- the postgresql profile: the hub's state in PostgreSQL --------------
      PGVOL = VOL + "/postgresql"

      def psql(sql):
          """Run `sql` as the hub's own account over the local socket (peer auth)."""
          return pghub.succeed(
              f"sudo -u ah psql -h /run/postgresql -d ah -tA -c \"{sql}\""
          ).strip()

      with subtest("postgresql profile: PostgreSQL's cluster is on the volume, the hub is up"):
          pghub.wait_for_unit("multi-user.target")
          pghub.wait_for_unit("postgresql.service")
          pghub.wait_for_unit("ah-fleet-hub.service")
          pghub.wait_until_succeeds(f"curl -fsS {REST}/api/v1/healthz", timeout=600)
          pghub.succeed(f"findmnt -no SOURCE {VOL} | grep -qx /dev/vdb")
          pghub.succeed(f"test -f {PGVOL}/16/PG_VERSION")
          # The volume's root keeps its 0700 ah:ah mode; PostgreSQL reaches its
          # directory through the bind mount in its unit's namespace.
          assert pghub.succeed(f"stat -c '%a %U:%G' {VOL}").strip() == "700 ah:ah"
          assert pghub.succeed(f"stat -c '%a %U' {PGVOL}/16").strip() == "700 postgres"
          required = pghub.succeed(
              "systemctl show -p RequiresMountsFor --value postgresql.service"
          ).split()
          assert VOL in required, required

      with subtest("postgresql profile: the mode is selected through the unit's environment only"):
          env = pghub.succeed("systemctl show -p Environment --value ah-fleet-hub.service")
          assert "AH_HUB_POSTGRES_URL=postgresql:///ah?host=/run/postgresql" in env, env
          assert "user=ah" in env, env
          # The URL carries no password: peer authentication needs none.
          # `systemctl show` quotes a value that holds shell-special characters
          # (the URL's `&`), so match the assignment wherever its quote starts.
          import re
          match = re.search(r"AH_HUB_POSTGRES_URL=([^\"\s]+)", env)
          assert match, env
          assert "@" not in match.group(1), match.group(1)
          # Only the unit's own environment selects the mode: the daemon's
          # database path is still the SQLite file.
          assert "AH_DAEMON_DB_PATH=/var/lib/ah/db/daemon.sqlite" in env, env

      with subtest("postgresql profile: the hub's own role owns a database holding the hub schema"):
          assert psql("SELECT current_user") == "ah"
          assert psql("SELECT datname FROM pg_database WHERE datname = 'ah'") == "ah"
          assert psql("SELECT pg_get_userbyid(datdba) FROM pg_database WHERE datname = 'ah'") == "ah"
          assert psql("SELECT rolsuper FROM pg_roles WHERE rolname = 'ah'") == "f"
          tables = psql(
              "SELECT count(*) FROM pg_tables WHERE schemaname = 'public' "
              "AND tablename IN ('sessions', 'executor_gateways', 'issued_svids', 'drafts')"
          )
          assert tables == "4", tables
          assert psql("SELECT count(*) FROM pg_policies") == "0"
          # Another local role is not let in without a password.
          # `-w` never prompts: without it psql waits for a password on the
          # terminal, which is what refusing scram-sha-256 looks like here.
          pghub.fail("sudo -u nobody psql -w -h /run/postgresql -d ah -tA -c 'SELECT 1' < /dev/null")

      with subtest("postgresql profile: the token redeems once and the owner key works"):
          token = pghub.succeed(f"cat {TOKEN_FILE}").strip()
          secret = token[len("bootstrap_v1_"):]
          status, _ = redeem(pghub, "bootstrap_v1_" + "x" * len(secret))
          assert status == 401, status
          status, body = redeem(pghub, token)
          assert status == 200, (status, body)
          pg_key = json.loads(body)["api_key"]
          assert pg_key.startswith("ahk_")
          status, body = redeem(pghub, token)
          assert status == 410, (status, body)
          pghub.fail(f"test -e {HASH_FILE}")
          code = pghub.succeed(
              f"curl -sS -o /dev/null -w '%{{http_code}}' -H 'Authorization: ApiKey {pg_key}' {REST}/api/v1/executors"
          )
          assert code == "200", code
          code = pghub.succeed(f"curl -sS -o /dev/null -w '%{{http_code}}' {REST}/api/v1/executors")
          assert code == "401", code

      with subtest("postgresql profile: a REST write lands in PostgreSQL and survives a restart"):
          draft = json.dumps({
              "prompt": "state in postgres",
              "repo": {"mode": "none"},
              "agents": [],
              "runtime": {"type": "local"},
              "delivery": {"mode": "patch"},
          })
          reply = pghub.succeed(
              "curl -sS -X POST -H 'Content-Type: application/json' "
              f"-H 'Authorization: ApiKey {pg_key}' -d '{draft}' {REST}/api/v1/drafts"
          )
          draft_id = json.loads(reply)["id"]
          assert psql(f"SELECT count(*) FROM drafts WHERE id = '{draft_id}'") == "1"
          pghub.succeed("systemctl restart ah-fleet-hub.service")
          pghub.wait_until_succeeds(f"curl -fsS {REST}/api/v1/healthz", timeout=600)
          assert psql(f"SELECT count(*) FROM drafts WHERE id = '{draft_id}'") == "1"
          code = pghub.succeed(
              f"curl -sS -o /dev/null -w '%{{http_code}}' -H 'Authorization: ApiKey {pg_key}' {REST}/api/v1/drafts/{draft_id}"
          )
          assert code == "200", code
          status, body = redeem(pghub, token)
          assert status == 410, (status, body)

      with subtest("postgresql profile: the routing store is in PostgreSQL, not in the per-host SQLite file"):
          routes = f"{REST}/api/v1/notification-routes"
          auth = f"-H 'Authorization: ApiKey {pg_key}' -H 'Content-Type: application/json'"
          body = json.dumps({
              "owner_scope": "user",
              "owner_id": "vm-user",
              "name": "approvals to the inbox",
              "match_filter": {"kind": {"kind": "any_of", "kinds": ["DraftApproval"]}},
              "sink_kind": {"kind": "webui_inbox"},
              "sink_config": {},
              "priority": 10,
              "fanout": "first_available",
              "failover": None,
              "enabled": True,
          })
          # It answered 503 before the routing store moved to PostgreSQL.
          code = pghub.succeed(f"curl -sS -o /dev/null -w '%{{http_code}}' {auth} {routes}")
          assert code == "200", code
          reply = pghub.succeed(f"curl -sS -X POST {auth} -d '{body}' {routes}")
          route_id = json.loads(reply)["id"]
          assert psql(f"SELECT count(*) FROM notification_routes WHERE id = '{route_id}'") == "1"
          pghub.succeed(
              f"curl -sS -X PATCH {auth} -d '{{\"priority\": 500}}' {routes}/{route_id} | grep -q 500"
          )
          assert psql(f"SELECT priority FROM notification_routes WHERE id = '{route_id}'") == "500"
          # The per-host SQLite file keeps only the queue; it holds no route.
          sqlite_routes = pghub.succeed(
              f"sqlite3 {VOL}/db/daemon.sqlite 'SELECT COUNT(*) FROM notification_routes'"
          ).strip()
          assert sqlite_routes == "0", sqlite_routes
          # The route survives a hub restart, and a delete removes the row.
          pghub.succeed("systemctl restart ah-fleet-hub.service")
          pghub.wait_until_succeeds(f"curl -fsS {REST}/api/v1/healthz", timeout=600)
          code = pghub.succeed(f"curl -sS -o /dev/null -w '%{{http_code}}' {auth} {routes}/{route_id}")
          assert code == "200", code
          code = pghub.succeed(f"curl -sS -o /dev/null -w '%{{http_code}}' -X DELETE {auth} {routes}/{route_id}")
          assert code == "204", code
          assert psql("SELECT count(*) FROM notification_routes") == "0"

      with subtest("postgresql profile: the inbox is in PostgreSQL, not in the per-host SQLite file"):
          inbox = f"{REST}/api/v1/notifications"
          auth = f"-H 'Authorization: ApiKey {pg_key}' -H 'Content-Type: application/json'"
          item = json.dumps({
              "recipient": {"kind": "user", "id": "vm-user"},
              "kind": "TaskCompletion",
              "urgency": "Medium",
              "source": {"kind": "infrastructure", "component": "ah-fleet-hub-volume-test"},
              "payload": {
                  "title": "vm inbox item",
                  "body": "published over REST",
                  "body_format": "markdown",
                  "attachments": [],
                  "extras": {},
              },
              "expect_response": True,
          })
          reply = pghub.succeed(f"curl -sS -X POST {auth} -d '{item}' {inbox}")
          item_id = json.loads(reply)["id"]
          # The item and its WebUI inbox delivery are PostgreSQL rows (read over
          # the peer-authenticated socket) ...
          assert psql(f"SELECT count(*) FROM notifications WHERE id = '{item_id}'") == "1"
          assert psql(
              f"SELECT count(*) FROM notification_deliveries WHERE notification_id = '{item_id}'"
          ) == "1"
          # ... and the per-host SQLite file holds no inbox row at all.
          for table in ("notifications", "notification_deliveries"):
              sqlite_rows = pghub.succeed(
                  f"sqlite3 {VOL}/db/daemon.sqlite 'SELECT COUNT(*) FROM {table}'"
              ).strip()
              assert sqlite_rows == "0", (table, sqlite_rows)
          # The inbox endpoints read and write it there: list, acknowledge.
          listing = pghub.succeed(f"curl -sS {auth} '{inbox}?recipient_user=vm-user'")
          assert item_id in listing, listing
          code = pghub.succeed(f"curl -sS -o /dev/null -w '%{{http_code}}' -X POST {auth} -d '{{}}' {inbox}/{item_id}/acknowledge")
          assert code.startswith("2"), code
          assert psql(
              f"SELECT count(*) FROM notification_deliveries WHERE notification_id = '{item_id}' AND state = 'acknowledged'"
          ) == "1"
          # It survives a hub restart (the state is the volume's PostgreSQL, not
          # process memory).
          pghub.succeed("systemctl restart ah-fleet-hub.service")
          pghub.wait_until_succeeds(f"curl -fsS {REST}/api/v1/healthz", timeout=600)
          listing = pghub.succeed(f"curl -sS {auth} '{inbox}?recipient_user=vm-user'")
          assert item_id in listing, listing
          assert psql("SELECT count(*) FROM notifications") == "1"

      with subtest("internal-ca TLS: the first boot creates the CA, the pin and the endpoint"):
          tlshub.wait_for_unit("multi-user.target")
          tlshub.wait_for_unit("ah-hub-tls-internal.service")
          tlshub.wait_for_unit("ah-hub-first-boot.service")
          tlshub.wait_for_unit("nginx.service")
          tlshub.wait_for_unit("ah-fleet-hub.service")
          tlshub.wait_until_succeeds(f"curl -fsS {REST}/api/v1/healthz", timeout=600)
          for name, mode in [
              ("root-ca.crt", "644"), ("root-ca.key", "600"),
              ("server-chain.crt", "644"), ("server.key", "600"),
          ]:
              got = tlshub.succeed(f"stat -c '%a %U' {TLS_DIR}/{name}").strip()
              assert got == f"{mode} ah", (name, got)
          # nginx cannot read the hub account's files, so it holds them as
          # systemd credentials.
          # (`systemctl show -p LoadCredential` prints nothing on this systemd, so
          # the unit text, which names the credential, is what is checked.)
          tlshub.succeed("systemctl cat nginx.service | grep -q 'LoadCredential=tls.crt:.*server-chain.crt'")
          # The certificate covers the machine's address as an IP SAN.
          sans = tlshub.succeed(
              f"openssl x509 -in {TLS_DIR}/server-chain.crt -noout -ext subjectAltName"
          )
          assert f"IP Address:{TLS_IP}" in sans, sans
          # The token carries the root's SPKI fingerprint, computed here
          # independently of `ah` with openssl.
          expected = tlshub.succeed(
              f"openssl x509 -in {TLS_DIR}/root-ca.crt -pubkey -noout "
              "| openssl pkey -pubin -outform der | sha256sum | cut -d' ' -f1"
          ).strip()
          tls_token = tlshub.succeed("cat /run/ah-bootstrap/initial-token").strip()
          assert tls_token.endswith("_fp_" + expected), (tls_token[-80:], expected)
          # The secret part is still the only thing hashed on the volume.
          hub_secret = tls_token[len("bootstrap_v1_"):].split("_fp_")[0]
          digest = tlshub.succeed(f"printf %s '{hub_secret}' | sha256sum | cut -d' ' -f1").strip()
          assert tlshub.succeed(f"cat {VOL}/bootstrap/bootstrap-token.hash").strip() == digest

      with subtest("internal-ca TLS: nginx serves the chain, redirects port 80 with 308"):
          tlsclient.wait_for_unit("multi-user.target")
          ca_pem = tlshub.succeed(f"cat {TLS_DIR}/root-ca.crt")
          tlsclient.succeed(f"cat > /tmp/root-ca.crt <<'EOF'\n{ca_pem}EOF")
          # The system roots do not know the internal CA.
          tlsclient.fail(f"curl -sS --max-time 20 https://{TLS_IP}/api/v1/healthz")
          # With the root, the endpoint on the bare IP verifies.
          tlsclient.succeed(f"curl -fsS --max-time 20 --cacert /tmp/root-ca.crt https://{TLS_IP}/api/v1/healthz")
          # The server presents the root after its own certificate.
          shown = tlsclient.succeed(
              f"echo | openssl s_client -showcerts -connect {TLS_IP}:443 2>/dev/null | grep -c 'BEGIN CERTIFICATE'"
          ).strip()
          assert shown == "2", shown
          code = tlsclient.succeed(
              f"curl -sS -o /dev/null -w '%{{http_code}} %{{redirect_url}}' http://{TLS_IP}/api/v1/healthz"
          ).strip()
          assert code.startswith("308 https://"), code
          # The REST listener itself stays on loopback: not reachable by IP.
          tlsclient.fail(f"curl -sS --max-time 10 http://{TLS_IP}:${toString restPort}/api/v1/healthz")

      with subtest("internal-ca TLS: ah login pins the root, stores it and verifies later"):
          env = "HOME=/root AH_HOME=/root/.config/agent-harbor"
          # A wrong fingerprint is refused before the token is sent.
          bad = tls_token.replace(expected, "0" * 64)
          tlsclient.fail(
              f"{env} ${ahPkg}/bin/ah login --server https://{TLS_IP} --bootstrap-token '{bad}' --json "
              "</dev/null >/tmp/bad.json 2>/tmp/bad.err"
          )
          tlsclient.succeed("grep -q 'does not contain the root CA pinned' /tmp/bad.err")
          tlsclient.succeed("test ! -e /root/.config/agent-harbor/certs")
          tlshub.succeed(f"test -s {VOL}/bootstrap/bootstrap-token.hash")
          # The right one claims the hub.
          tlsclient.succeed(
              f"{env} ${ahPkg}/bin/ah login --server https://{TLS_IP} --bootstrap-token '{tls_token}' --json "
              "--device-name vm-client </dev/null >/tmp/login.json 2>/tmp/login.err"
          )
          out = json.loads(tlsclient.succeed("cat /tmp/login.json"))
          assert out["auth"] == "bootstrap_token", out
          saved = f"/root/.config/agent-harbor/certs/{TLS_IP}.crt"
          saved_fp = tlsclient.succeed(
              f"openssl x509 -in {saved} -pubkey -noout "
              "| openssl pkey -pubin -outform der | sha256sum | cut -d' ' -f1"
          ).strip()
          assert saved_fp == expected, (saved_fp, expected)
          tlsclient.succeed("grep -q 'ca_cert_file' /root/.config/agent-harbor/config.toml")
          tlsclient.succeed(f"grep -q '{saved}' /root/.config/agent-harbor/config.toml")
          # The hub consumed the token, and the durable key works over the
          # verified endpoint using only the saved root.
          tlshub.fail(f"test -e {VOL}/bootstrap/bootstrap-token.hash")
          tlshub.succeed(f"test -s {VOL}/api-keys/owner.hash")
          key = tlsclient.succeed(
              "cat /root/.config/agent-harbor/keys/" + TLS_IP + ".apikey"
          ).strip()
          tlsclient.succeed(
              f"curl -fsS --cacert {saved} -H 'Authorization: ApiKey {key}' https://{TLS_IP}/api/v1/executors"
          )
          # A later `ah login --server <name>` verifies through the catalog's CA.
          tlsclient.succeed(
              f"{env} ${ahPkg}/bin/ah login --server {TLS_IP} --json </dev/null >/tmp/relogin.json 2>/tmp/relogin.err"
          )
          assert json.loads(tlsclient.succeed("cat /tmp/relogin.json"))["auth"] == "api_key"

      with subtest("internal-ca TLS: a reboot after the claim still brings the hub up"):
          # `ah-hub-first-boot` refuses a claimed hub; its condition skips it.
          tlshub.shutdown()
          tlshub.start()
          tlshub.wait_for_unit("ah-fleet-hub.service")
          tlshub.wait_for_unit("nginx.service")
          tlshub.wait_until_succeeds(f"curl -fsS {REST}/api/v1/healthz", timeout=600)
          tlsclient.succeed(f"curl -fsS --max-time 20 --cacert /tmp/root-ca.crt https://{TLS_IP}/api/v1/healthz")
          # The root, and so every pin, survived.
          again = tlshub.succeed(
              f"openssl x509 -in {TLS_DIR}/root-ca.crt -pubkey -noout "
              "| openssl pkey -pubin -outform der | sha256sum | cut -d' ' -f1"
          ).strip()
          assert again == expected

      with subtest("the hub refuses to start when /var/lib/ah is not a mountpoint"):
          rootvol.wait_for_unit("multi-user.target")
          rootvol.fail(f"mountpoint -q {VOL}")
          rootvol.wait_until_succeeds("systemctl is-failed ah-hub-first-boot.service", timeout=120)
          rootvol.succeed(
              "journalctl -u ah-hub-first-boot.service --no-pager | grep -q 'is not a separate mountpoint'"
          )
          # The hub did not start (it requires the first boot) and nothing of
          # its state landed on the root volume.
          rootvol.fail("systemctl is-active ah-fleet-hub.service")
          # Never started: the failed Requires= cancelled its start job.
          state = rootvol.succeed("systemctl show -p ActiveState --value ah-fleet-hub.service").strip()
          assert state == "inactive", state
          rootvol.fail(f"test -e {VOL}/db/daemon.sqlite")
          rootvol.fail(f"test -e {VOL}/identity/ca.crt")
          rootvol.fail(f"test -e {VOL}/bootstrap/bootstrap-token.hash")
          rootvol.fail("test -e /run/ah-bootstrap/initial-token")
          # Run by hand (the unit's own pre-start script), the check names the
          # cause and refuses too.
          script = rootvol.succeed(
              "systemctl show -p ExecStartPre --value ah-fleet-hub.service"
          )
          path = [w for w in script.replace(";", " ").split() if w.startswith("path=")][0][len("path="):]
          path = path.lstrip("+")
          rootvol.fail(path)
    '';
}
