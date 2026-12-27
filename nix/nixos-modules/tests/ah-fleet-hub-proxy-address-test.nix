# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test of the address the fleet hub's own nginx connects from
# (`services.agent-harbor.fleet-hub.tls.proxyAddress`; the client address and
# scheme rules are specs/WebUI-PRD.md, WSIGN-AREQ5). The evaluation test
# (ah-fleet-hub-proxy-address-eval-test.nix) checks how the module renders; this
# one boots it with the real `ah` and checks, through HTTPS:
#
#   - the session cookie is `Secure`, also when the client sends its own
#     `X-Forwarded-Proto: http`;
#   - wrong passwords from one client throttle that client and no other;
#   - a client that sends `X-Forwarded-For` escapes its throttle with it no more
#     than it throttles the client it names;
#   - only nginx's user can connect from the address: not an ordinary user, the
#     hub's account or root, before and after a reload of the host's firewall
#     that flushes the whole ruleset;
#   - an operator's `[webui]` keys keep their values, and a `trusted-proxies`
#     among them does not widen the trust;
#   - the hub runs only while the rule is loaded: it restarts with the rule's
#     unit, comes back with it when the unit's process dies, and stays down when
#     the unit is stopped or cannot load the rule.
#
# Machines: `hub` has the nftables firewall with `flushRuleset`, the setting
# that deletes every other table on a reload; `iptableshub` has the default
# (iptables) firewall; `alice` and `bob` are clients with addresses of their
# own.
#
# Controls: the probe that must not connect is the same one that connects as
# nginx's user, and as the ordinary user once the rule is gone; a probe that
# fails for any reason but a refused or unanswered connection fails the test.
# The checks do not stop at the first failure: the test lists all of them.
#
# No mocks: the real `ah`, nginx, nft and systemd. The probe's own HTTP listener
# stands in for the hub where the hub, by design, is down.
#
# Run it against a locally built `ah` with
# `just test-nixos-fleet-hub-proxy-address`, or against the packaged one with
# `nix build .#checks.x86_64-linux.ah-fleet-hub-proxy-address-test`.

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
  probePort = 8099;
  volume = "/var/lib/ah";

  ahPkg = import ./ah-vm-test-package.nix {
    inherit
      pkgs
      ahPackage
      ahBinary
      runtimeLibraryPath
      ;
    testName = "fleet-hub-proxy-address-test";
  };

  hubModule =
    { pkgs, ... }:
    {
      imports = [ ../ah-fleet-hub.nix ];
      virtualisation.memorySize = 2048;
      virtualisation.emptyDiskImages = [ 512 ];
      # The test VM framework replaces `fileSystems`, so the mount the module
      # declares is declared again here (as in ah-fleet-hub-volume-test.nix).
      virtualisation.fileSystems.${volume} = {
        device = "/dev/vdb";
        fsType = "ext4";
        options = [
          "nosuid"
          "nodev"
        ];
        autoFormat = true;
      };
      environment.systemPackages = [
        pkgs.curl
        pkgs.nftables
      ];
      services.agent-harbor.fleet-hub = {
        enable = true;
        package = ahPkg;
        rest.port = restPort;
        # Executors dial this; nothing connects in this test.
        gatewayUrl = "https://hub.example.test:4433";
        dataVolume = {
          enable = true;
          device = "/dev/vdb";
        };
        # No domain and no certificate: the internal CA is selected.
        tls.enable = true;
      };
      # An ordinary local user, and a listener that is up whatever the hub does.
      users.users.mallory.isNormalUser = true;
      systemd.services.probe-listener = {
        wantedBy = [ "multi-user.target" ];
        serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 -m http.server ${toString probePort} --bind 127.0.0.1 --directory /var/empty";
      };
    };

  client = {
    virtualisation.memorySize = 512;
    environment.systemPackages = [ pkgs.curl ];
  };
in
pkgs.testers.runNixOSTest {
  name = "ah-fleet-hub-proxy-address-test";

  nodes = {
    hub = {
      imports = [ hubModule ];
      networking.nftables = {
        enable = true;
        flushRuleset = true;
      };
    };
    iptableshub.imports = [ hubModule ];
    alice.imports = [ client ];
    bob.imports = [ client ];
  };

  testScript =
    { nodes, ... }:
    ''
      import json
      import time
      from contextlib import contextmanager

      # `or`: a module without the option still runs the checks, and fails them.
      PROXY = "${nodes.hub.services.agent-harbor.fleet-hub.tls.proxyAddress or "127.65.72.1"}"
      HUB_IP = "${nodes.hub.networking.primaryIPAddress}"
      IPTABLES_IP = "${nodes.iptableshub.networking.primaryIPAddress}"
      ALICE_IP = "${nodes.alice.networking.primaryIPAddress}"
      BOB_IP = "${nodes.bob.networking.primaryIPAddress}"
      REST_PORT = ${toString restPort}
      PROBE_PORT = ${toString probePort}
      VOL = "${volume}"
      RULE = "ah-hub-proxy-address.service"
      HUB_UNIT = "ah-fleet-hub.service"
      SIGN_IN = "/api/v1/auth/password/session"
      PASSWORD = "correct horse battery staple"
      WRONG = "not the password at all"

      failures: list[str] = []

      @contextmanager
      def check(name):
          """A subtest whose failure is recorded, so that the others still run."""
          with subtest(name):
              try:
                  yield
              except Exception as error:
                  print(f"CHECK FAILED: {name}: {error}")
                  failures.append(f"{name}: {error}")
              else:
                  print(f"CHECK PASSED: {name}")

      def sign_in(machine, base, password, *headers, keep=False):
          """Post the password; the status and the lower-cased response headers."""
          body = json.dumps({"password": password, "keepSignedIn": keep})
          extra = " ".join(f"-H '{header}'" for header in headers)
          host = base.partition("://")[2]
          ca = f"--cacert /tmp/{host}.crt" if base.startswith("https:") else ""
          out = machine.succeed(
              f"curl -sS --max-time 60 {ca} -D - -o /dev/null "
              f"-X POST -H 'Content-Type: application/json' {extra} -d '{body}' {base}{SIGN_IN}"
          )
          lines = [line.strip() for line in out.splitlines() if line.strip()]
          # The last status line: curl also prints interim (1xx) responses.
          start = max(i for i, line in enumerate(lines) if line.startswith("HTTP/"))
          fields = {}
          for line in lines[start + 1:]:
              name, _, value = line.partition(":")
              fields[name.lower()] = value.strip()
          return int(lines[start].split()[1]), fields

      def expect(status, got, what):
          assert got[0] == status, f"{what}: expected {status}, got {got[0]} {got[1]}"

      def cookie_attributes(fields):
          cookie = fields.get("set-cookie", "")
          assert cookie.startswith("ah_ui_session="), f"no session cookie in {fields}"
          return [part.strip().lower() for part in cookie.split(";")[1:]]

      def throttle(machine, base, *headers):
          """Fail until the wait is longer than anything the test does meanwhile."""
          failed = 0
          for _ in range(40):
              status, fields = sign_in(machine, base, WRONG, *headers)
              if status == 429:
                  wait = int(fields["retry-after"])
                  if wait >= 45:
                      return
                  time.sleep(wait)
              else:
                  assert status == 401, (status, fields)
                  failed += 1
          raise AssertionError(f"not throttled for 45 s after {failed} wrong passwords")

      def connects(machine, user, address, port):
          """Whether `user` can connect to 127.0.0.1:port from `address`."""
          status, out = machine.execute(
              f"runuser -u {user} -- curl -sS --max-time 5 --interface 'host!{address}' "
              f"-o /dev/null http://127.0.0.1:{port}/ 2>&1"
          )
          # 7: refused; 28: no answer. Anything else is a broken probe.
          assert status in (0, 7, 28), f"probe as {user} from {address}: curl {status}: {out}"
          return status == 0

      def only_nginx_uses_the_address(machine):
          for port in (REST_PORT, PROBE_PORT):
              assert connects(machine, "nginx", PROXY, port), f"nginx cannot connect to {port} from {PROXY}"
              # The same probe from the ordinary address works: it is the rule
              # that stops the next ones.
              assert connects(machine, "mallory", "127.0.0.1", port), f"the listener on {port} is down"
              reached = [
                  user for user in ("mallory", "ah", "root")
                  if connects(machine, user, PROXY, port)
              ]
              assert not reached, f"{reached} connected to {port} from {PROXY}"

      def hub_state(machine):
          return machine.succeed("systemctl show -p ActiveState --value ah-fleet-hub.service").strip()

      def started(machine, unit):
          """When the unit's main process started, in microseconds of uptime; 0 for none."""
          return int(machine.succeed(
              f"systemctl show -p ExecMainStartTimestampMonotonic --value {unit}"
          ))

      def hub_follows_the_rule(machine, action):
          """`action` replaces the rule's process: a new hub starts after it."""
          rule_before, hub_before = started(machine, RULE), started(machine, HUB_UNIT)
          assert 0 < rule_before < hub_before, (rule_before, hub_before)
          action()
          machine.wait_until_succeeds(
              f"test $(systemctl show -p ExecMainStartTimestampMonotonic --value {HUB_UNIT})"
              f" -gt {hub_before} && systemctl is-active {HUB_UNIT} && systemctl is-active {RULE}",
              timeout=120,
          )
          rule_after, hub_after = started(machine, RULE), started(machine, HUB_UNIT)
          assert rule_before < rule_after < hub_after, (rule_before, rule_after, hub_after)
          wait_for_hub(machine)
          only_nginx_uses_the_address(machine)
          got = sign_in(bob, HUB, PASSWORD)
          expect(204, got, "bob signs in")
          assert "secure" in cookie_attributes(got[1]), got[1]

      def wait_for_hub(machine):
          machine.wait_until_succeeds(
              f"curl -fsS http://127.0.0.1:{REST_PORT}/api/v1/healthz", timeout=600
          )

      def write(machine, path, text, owner="root"):
          machine.succeed(f"cat > {path} <<'EOF'\n{text}\nEOF\nchown {owner} {path} && chmod 600 {path}")

      start_all()
      for client in (alice, bob):
          client.wait_for_unit("multi-user.target")
      for machine, address in ((hub, HUB_IP), (iptableshub, IPTABLES_IP)):
          machine.wait_for_unit("multi-user.target")
          machine.wait_for_unit("nginx.service")
          machine.wait_for_unit("probe-listener.service")
          wait_for_hub(machine)
          machine.wait_for_open_port(PROBE_PORT, "127.0.0.1")
          root = machine.succeed(f"cat {VOL}/identity/tls-internal/root-ca.crt").strip()
          for client in (alice, bob):
              write(client, f"/tmp/{address}.crt", root)
          write(machine, "/run/webui-password", PASSWORD, "ah")
          machine.succeed(
              f"runuser -u ah -- env HOME={VOL} AH_HOME={VOL} ${ahPkg}/bin/ah server set-password "
              f"--db-path {VOL}/db/daemon.sqlite --password-file /run/webui-password"
          )
      HUB = f"https://{HUB_IP}"
      IPTABLES_HUB = f"https://{IPTABLES_IP}"

      with check("the session cookie is Secure behind the hub's own nginx"):
          got = sign_in(bob, HUB, PASSWORD)
          expect(204, got, "bob signs in")
          assert "secure" in cookie_attributes(got[1]), got[1]

      with check("a client's own X-Forwarded-Proto does not take Secure away"):
          got = sign_in(bob, HUB, PASSWORD, "X-Forwarded-Proto: http")
          expect(204, got, "bob signs in")
          assert "secure" in cookie_attributes(got[1]), got[1]

      with check("wrong passwords throttle the client that sent them and no other"):
          throttle(alice, HUB)
          expect(429, sign_in(alice, HUB, PASSWORD), "alice, throttled")
          expect(204, sign_in(bob, HUB, PASSWORD), "bob, who sent no wrong password")
          # Alice is still waiting, so bob did not merely come after the wait.
          expect(429, sign_in(alice, HUB, PASSWORD), "alice, still throttled")

      with check("a client's X-Forwarded-For changes neither its throttle nor another's"):
          spoofed = [f"X-Forwarded-For: {BOB_IP}", "X-Forwarded-Proto: https"]
          throttle(alice, IPTABLES_HUB, *spoofed)
          expect(204, sign_in(bob, IPTABLES_HUB, PASSWORD), "bob, whom alice named")
          expect(429, sign_in(alice, IPTABLES_HUB, PASSWORD), "alice, under her own address")
          expect(
              429,
              sign_in(alice, IPTABLES_HUB, PASSWORD, "X-Forwarded-For: 198.51.100.7"),
              "alice, naming a new address",
          )

      with check("only nginx's user connects from the proxy's address (nftables firewall)"):
          only_nginx_uses_the_address(hub)

      with check("only nginx's user connects from the proxy's address (iptables firewall)"):
          only_nginx_uses_the_address(iptableshub)

      with check("a firewall reload that flushes the ruleset keeps the rule"):
          hub.succeed("nft add table ip flushed-by-the-reload")
          hub.succeed("systemctl reload nftables.service")
          # The reload did flush: a table with no owner is gone.
          hub.fail("nft list table ip flushed-by-the-reload")
          only_nginx_uses_the_address(hub)
          assert hub_state(hub) == "active", "the hub went down with the reload"

      with check("an iptables firewall reload keeps the rule"):
          iptableshub.succeed("systemctl reload firewall.service")
          only_nginx_uses_the_address(iptableshub)
          assert hub_state(iptableshub) == "active", "the hub went down with the reload"

      with check("an operator's [webui] keys stand and cannot widen the trust"):
          write(
              hub,
              f"{VOL}/config.toml",
              '[webui]\nkeep-signed-in-days = 3\ntrusted-proxies = ["127.0.0.1"]',
              "ah:ah",
          )
          hub.succeed("systemctl restart ah-fleet-hub.service")
          wait_for_hub(hub)
          got = sign_in(bob, HUB, PASSWORD, keep=True)
          expect(204, got, "bob signs in")
          attributes = cookie_attributes(got[1])
          assert f"max-age={3 * 86400}" in attributes, attributes
          assert "secure" in attributes, attributes
          # A local process on 127.0.0.1 is no proxy, whatever that file says.
          got = sign_in(
              hub, f"http://127.0.0.1:{REST_PORT}", PASSWORD, "X-Forwarded-Proto: https"
          )
          expect(204, got, "a local process signs in")
          assert "secure" not in cookie_attributes(got[1]), got[1]

      with check("a restart of the rule's unit restarts the hub behind it"):
          hub_follows_the_rule(hub, lambda: hub.succeed(f"systemctl restart {RULE}"))

      with check("when the rule's process dies, the hub comes back behind a new rule"):
          hub_follows_the_rule(hub, lambda: hub.succeed(f"systemctl kill --signal=KILL {RULE}"))

      with check("a hub the operator stopped stays stopped while the rule is loaded"):
          hub.succeed(f"systemctl is-active {HUB_UNIT}")
          try:
              hub.succeed(f"systemctl stop {HUB_UNIT}")
              time.sleep(5)
              # `failed`: its process ended badly at the stop. It is down too.
              assert hub_state(hub) in ("inactive", "failed"), hub_state(hub)
              hub.succeed(f"systemctl is-active {RULE}")
          finally:
              # The next checks need a running hub, whatever this one found.
              hub.succeed(f"systemctl start {HUB_UNIT}")
              wait_for_hub(hub)

      with check("the hub stops when the rule's unit is stopped, and stays stopped"):
          hub.succeed(f"systemctl is-active {HUB_UNIT}", f"systemctl stop {RULE}")
          hub.wait_until_fails("systemctl is-active ah-fleet-hub.service", timeout=120)
          time.sleep(15)
          assert hub_state(hub) in ("inactive", "failed"), hub_state(hub)
          assert not connects(hub, "mallory", "127.0.0.1", REST_PORT), "the hub still listens"

      with check("control: without the rule another user connects from the proxy's address"):
          assert connects(hub, "mallory", PROXY, PROBE_PORT), "the probe proves nothing"

      with check("starting the hub again loads the rule again"):
          hub.succeed("systemctl start ah-fleet-hub.service")
          wait_for_hub(hub)
          only_nginx_uses_the_address(hub)

      with check("the hub does not run when the rule cannot be loaded"):
          # The unit as it is, without the right to change the firewall.
          dropin = f"/run/systemd/system/{RULE}.d"
          iptableshub.succeed(f"mkdir -p {dropin}")
          write(iptableshub, f"{dropin}/unprivileged.conf", "[Service]\nCapabilityBoundingSet=")
          iptableshub.succeed("systemctl daemon-reload")
          iptableshub.execute(f"systemctl stop ah-fleet-hub.service {RULE}")
          status, _ = iptableshub.execute("systemctl start ah-fleet-hub.service")
          assert status != 0, "the hub's start succeeded"
          state = hub_state(iptableshub)
          assert state in ("inactive", "failed"), state
          assert not connects(iptableshub, "mallory", "127.0.0.1", REST_PORT), "the hub listens"
          iptableshub.succeed(f"journalctl -u {RULE} --no-pager | grep -q 'was not loaded'")
          # It is tried again a few times and then stays failed, where an
          # operator sees it.
          iptableshub.wait_until_succeeds(f"systemctl is-failed {RULE}", timeout=180)
          time.sleep(5)
          iptableshub.succeed(f"systemctl is-failed {RULE}")
          assert hub_state(iptableshub) in ("inactive", "failed"), hub_state(iptableshub)

      # Not a finding of this test, but it must not go unseen either.
      for machine in (hub, iptableshub):
          _, dumps = machine.execute(
              f"journalctl -u {HUB_UNIT} --no-pager -o short-monotonic | grep 'code=dumped'"
          )
          for line in dumps.splitlines():
              print(f"HUB CRASHED on {machine.name}: {line}")

      assert not failures, "failed checks:\n" + "\n".join(failures)
    '';
}
