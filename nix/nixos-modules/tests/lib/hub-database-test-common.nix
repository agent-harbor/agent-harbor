# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Shared pieces of the hub database VM tests (t_hub_pg_failover,
# t_hub_pg_backup_restore): a throwaway PKI, test passwords, and a module that
# delivers them to a VM the way a deployment's secret manager would.
#
# Why test secrets are acceptable here: the material is generated at build
# time for these VMs only, it protects nothing, and the modules under test
# read every secret from a file path, so the delivery below exercises the same
# code path a real secret manager does. Keys are copied out of the store into
# /run/secrets at boot because PostgreSQL and etcd refuse world-readable keys.

{ pkgs }:

let
  inherit (pkgs) lib;
in
rec {
  serviceName = "hub-db.test";

  # A CA and one certificate per host, complete by RFC 5280: Patroni runs on
  # Python 3.13, whose default VERIFY_X509_STRICT rejects a CA without
  # keyUsage and a leaf without an authority key identifier. Each has both serverAuth and
  # clientAuth (the same certificate serves PostgreSQL, the Patroni REST API,
  # the etcd listeners and Patroni's etcd client). `hosts` is
  # name -> address; every certificate also names `serviceName`.
  mkPki =
    hosts:
    pkgs.runCommand "hub-db-test-pki" { nativeBuildInputs = [ pkgs.openssl ]; } ''
      mkdir -p $out
      cd $out
      openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3650 \
        -subj "/CN=hub-db test CA" -keyout ca.key -out ca.crt \
        -addext "basicConstraints=critical,CA:TRUE" \
        -addext "keyUsage=critical,keyCertSign,cRLSign" \
        -addext "subjectKeyIdentifier=hash"
      # An unrelated CA: a client that trusts it must refuse every node.
      openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3650 \
        -subj "/CN=hub-db unrelated CA" -keyout wrong-ca.key -out wrong-ca.crt \
        -addext "basicConstraints=critical,CA:TRUE" \
        -addext "keyUsage=critical,keyCertSign,cRLSign" \
        -addext "subjectKeyIdentifier=hash"
      rm wrong-ca.key
      ${lib.concatStrings (
        lib.mapAttrsToList (name: address: ''
          openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
            -subj "/CN=${name}" -keyout ${name}.key -out ${name}.csr
          printf '%s\n' \
            "subjectAltName=IP:${address},DNS:${name},DNS:${serviceName}" \
            "extendedKeyUsage=serverAuth,clientAuth" \
            "keyUsage=critical,digitalSignature,keyEncipherment" \
            "basicConstraints=critical,CA:FALSE" \
            "subjectKeyIdentifier=hash" \
            "authorityKeyIdentifier=keyid,issuer" > ${name}.ext
          openssl x509 -req -in ${name}.csr -CA ca.crt -CAkey ca.key -CAcreateserial \
            -days 3650 -extfile ${name}.ext -out ${name}.crt
        '') hosts
      )}
      rm -f *.csr *.ext *.srl
    '';

  passwords = {
    replication = pkgs.writeText "replication-password" "test-replication-password";
    rewind = pkgs.writeText "rewind-password" "test-rewind-password";
    restapi = pkgs.writeText "restapi-password" "test-restapi-password";
    hub = pkgs.writeText "hub-password" "test-hub-password";
    cipher = pkgs.writeText "cipher-pass" "test-repository-cipher-passphrase";
  };

  secretsDir = "/run/secrets/hub-db";

  # Delivers the secrets for `name` into `secretsDir` before any unit that
  # reads them starts. `owners` maps a file name to `user:group`.
  secretsModule =
    {
      pki,
      name,
      extraFiles ? { },
    }:
    { config, ... }:
    {
      systemd.services.hub-db-test-secrets = {
        description = "Test: deliver the hub database secrets";
        wantedBy = [ "multi-user.target" ];
        before = [
          "etcd.service"
          "patroni.service"
          "ah-hub-db-volumes.service"
          "haproxy.service"
        ];
        requiredBy =
          lib.optional config.services.etcd.enable "etcd.service"
          ++ lib.optional config.services.patroni.enable "patroni.service"
          ++ lib.optional config.services.haproxy.enable "haproxy.service";
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
        };
        script = ''
          set -eu
          d=${secretsDir}
          install -d -m 0755 $d
          install -m 0644 ${pki}/ca.crt $d/ca.crt
          install -m 0644 ${pki}/wrong-ca.crt $d/wrong-ca.crt
          install -m 0644 ${pki}/${name}.crt $d/node.crt
          ${lib.optionalString config.services.patroni.enable ''
            install -m 0600 -o postgres -g postgres ${pki}/${name}.key $d/node.key
            install -m 0400 -o postgres -g postgres ${passwords.replication} $d/replication-password
            install -m 0400 -o postgres -g postgres ${passwords.rewind} $d/rewind-password
            install -m 0400 -o postgres -g postgres ${passwords.restapi} $d/restapi-password
            install -m 0400 -o postgres -g postgres ${passwords.hub} $d/hub-password
            install -m 0400 -o postgres -g postgres ${passwords.cipher} $d/cipher-pass
          ''}
          ${lib.optionalString config.services.etcd.enable ''
            install -m 0600 -o etcd -g etcd ${pki}/${name}.key $d/etcd.key
          ''}
          ${lib.concatStrings (
            lib.mapAttrsToList (file: spec: ''
              install -m ${spec.mode or "0400"} -o ${spec.owner or "root"} -g ${spec.group or "root"} ${spec.source} $d/${file}
            '') extraFiles
          )}
        '';
      };
    };

  # Test addresses on the VLAN the test driver creates (eth1).
  staticAddress =
    address:
    { lib, ... }:
    {
      networking.interfaces.eth1.ipv4.addresses = lib.mkOverride 0 [
        {
          inherit address;
          prefixLength = 24;
        }
      ];
      networking.firewall.enable = false;
    };

  # The hub-database settings every test node shares; tests add volumes,
  # backup and restore settings on top.
  databaseNode =
    {
      name,
      members,
      etcdEndpoints,
      scope ? "hub-test",
    }:
    {
      services.agent-harbor.hub-database = {
        enable = true;
        inherit name scope;
        members = lib.mapAttrs (_: address: { inherit address; }) members;
        hub.clientNetworks = [ "192.168.1.0/24" ];
        hub.passwordFile = "${secretsDir}/hub-password";
        secrets = {
          replicationPasswordFile = "${secretsDir}/replication-password";
          rewindPasswordFile = "${secretsDir}/rewind-password";
          restApiPasswordFile = "${secretsDir}/restapi-password";
        };
        tls = {
          caFile = "${secretsDir}/ca.crt";
          certFile = "${secretsDir}/node.crt";
          keyFile = "${secretsDir}/node.key";
        };
        etcd = {
          endpoints = etcdEndpoints;
          tls = {
            caFile = "${secretsDir}/ca.crt";
            certFile = "${secretsDir}/node.crt";
            keyFile = "${secretsDir}/node.key";
          };
        };
        # Small enough for a test VM.
        parameters = {
          max_connections = 50;
          shared_buffers = "64MB";
        };
      };
      environment.systemPackages = [ pkgs.jq ];
      virtualisation.memorySize = lib.mkDefault 1024;
    };

  # psql through the router, as the hub connects: by the service name, with
  # the hub's password, `sslmode=verify-full` against the test CA. The result
  # is pasted into a Python string literal in the test scripts, so the
  # backslashes of the shell quoting of a quote are doubled to survive it.
  hubPsql =
    sql:
    lib.replaceStrings [ "\\" ] [ "\\\\" ] (
      "PGPASSWORD=test-hub-password psql -XAt -v ON_ERROR_STOP=1 "
      + "'host=${serviceName} port=5432 dbname=agent_harbor user=agent_harbor sslmode=verify-full sslrootcert=${secretsDir}/ca.crt connect_timeout=3' "
      + "-c ${lib.escapeShellArg sql}"
    );
}
