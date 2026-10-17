# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test for the `[inbound-email]` options of the Access Point module
# (services.agent-harbor.access-point.settings.inboundEmail and
# inboundEmailSecrets).
#
# It evaluates the module in a set of NixOS configurations and checks, without
# booting a VM:
#   1. the `[inbound-email]` section is absent by default and the unit's
#      ExecStart is unchanged;
#   2. `mailDomain` and `addressTemplate` (with the API limits and the IMAP
#      table) render with the server's kebab-case keys;
#   3. the evaluation-time refusals: both address keys, neither, a missing
#      login mail key on PostgreSQL (self-hosted and real-hosted), a missing
#      IMAP password, a secret file in the Nix store or relative, a secret
#      given twice, options while disabled, fromEnvironmentFile without a
#      serving EnvironmentFile;
#   4. secrets never reach the Nix store: the rendered TOML and the start
#      wrapper hold no secret value or path, and the wrapper exports each
#      `LoadCredential=` file as its environment variable.
#
# Stub justification: `package` and `migratePackage` are replaced by a shell
# script named `ah-rest-server` that records its arguments and the inbound
# environment variables. The properties under test are the module's rendering
# and its systemd wiring; building the real server would add a full Rust build
# without exercising anything more of the module. The server's own parsing of
# the rendered section is covered by the ah-config-types / ah-rest-server
# tests, and booting the real binary under this module by
# ah-access-point-test.nix.
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-access-point-inbound-email-eval-test

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  inherit (pkgs) lib;

  stubServer = pkgs.writeShellScriptBin "ah-rest-server" ''
    {
      printf 'ARGS %s\n' "$*"
      env | grep '^AH_INBOUND_' | sort
    } > "$AH_TEST_OUT"
  '';

  base = {
    boot.loader.grub.enable = false;
    fileSystems."/" = {
      device = "none";
      fsType = "tmpfs";
    };
    system.stateVersion = "25.05";
    services.agent-harbor.access-point = {
      enable = true;
      package = stubServer;
      migratePackage = stubServer;
    };
  };

  evaluate =
    module:
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit system pkgs;
      modules = [
        ../ah-access-point.nix
        base
        module
      ];
    }).config;

  failedAssertions = config: map (a: a.message) (lib.filter (a: !a.assertion) config.assertions);

  unit = config: config.systemd.services.agent-harbor-access-point.serviceConfig;

  # The `--config <file>` argument of the plain (wrapper-less) ExecStart.
  # `builtins.split` drops the string context, so it is put back to keep the
  # rendered file a build input of the check.
  configFileOf =
    config:
    let
      execStart = (unit config).ExecStart;
      words = lib.filter (w: lib.isString w && w != "") (builtins.split "[[:space:]\\\\]+" execStart);
      index = lib.lists.findFirstIndex (w: w == "--config") null words;
    in
    builtins.appendContext (builtins.elemAt words (index + 1)) (builtins.getContext execStart);

  multiTenantPostgres = {
    services.agent-harbor.access-point = {
      settings.databaseUrl = "postgresql://ah@localhost/agent_harbor";
      settings.execution.allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
      secretsFile = "/run/agent-harbor/access-point.env";
    };
  };

  realHostedBase = {
    services.agent-harbor.access-point = {
      settings.deploymentMode = "multi-tenant";
      settings.platform.enable = true;
      settings.execution.allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
      migrationSecretsFile = "/run/agent-harbor/migration.env";
      servingSecretsFile = "/run/agent-harbor/serving.env";
      migrationPhase = "full-current";
    };
  };

  inbound = settings: { services.agent-harbor.access-point.settings.inboundEmail = settings; };
  secrets = s: { services.agent-harbor.access-point.inboundEmailSecrets = s; };

  # -- Configurations ------------------------------------------------------

  defaultConfig = evaluate { };

  mailDomainConfig = evaluate {
    imports = [
      multiTenantPostgres
      (inbound {
        enable = true;
        mailDomain = "mail.example.com";
        maxMessageBytes = 1048576;
        signatureWindowSeconds = 120;
        adapterRequestsPerMinute = 6000;
      })
      (secrets {
        loginMailKeyFile = "/run/secrets/inbound-login-mail-key";
        adapterKeysFile = "/run/secrets/inbound-email-keys";
      })
    ];
  };

  addressTemplateConfig = evaluate {
    imports = [
      (inbound {
        enable = true;
        addressTemplate = "agents+{slug}.{purpose}@example.com";
        imap = {
          host = "imap.example.com";
          username = "catchall@example.com";
          port = 1993;
          tls = false;
          recipientHeader = "x-original-to";
          pollIntervalSeconds = 60;
        };
      })
      (secrets { imapPasswordFile = "/run/secrets/inbound-imap-password"; })
    ];
  };

  # Plain address template on SQLite without secrets: no wrapper, no
  # LoadCredential, and no login mail key required.
  sqliteTemplateConfig = evaluate (inbound {
    enable = true;
    addressTemplate = "{purpose}@ah.example.com";
  });

  # Hosted acceptance shape: real-hosted, mail domain, login mail key carried
  # by the serving EnvironmentFile.
  realHostedConfig = evaluate {
    imports = [
      realHostedBase
      (inbound {
        enable = true;
        mailDomain = "mail.agent-harbor.com";
      })
      (secrets {
        fromEnvironmentFile = [
          "AH_INBOUND_LOGIN_MAIL_KEY"
          "AH_INBOUND_EMAIL_KEYS"
        ];
      })
    ];
  };

  postgresEnvFileConfig = evaluate {
    imports = [
      multiTenantPostgres
      (inbound {
        enable = true;
        mailDomain = "mail.example.com";
      })
      (secrets { fromEnvironmentFile = [ "AH_INBOUND_LOGIN_MAIL_KEY" ]; })
    ];
  };

  bothConfig = evaluate (inbound {
    enable = true;
    mailDomain = "mail.example.com";
    addressTemplate = "{slug}.{purpose}@ah.example.com";
  });

  neitherConfig = evaluate (inbound {
    enable = true;
  });

  postgresNoKeyConfig = evaluate {
    imports = [
      multiTenantPostgres
      (inbound {
        enable = true;
        mailDomain = "mail.example.com";
      })
    ];
  };

  realHostedNoKeyConfig = evaluate {
    imports = [
      realHostedBase
      (inbound {
        enable = true;
        mailDomain = "mail.agent-harbor.com";
      })
    ];
  };

  imapNoPasswordConfig = evaluate (inbound {
    enable = true;
    addressTemplate = "{slug}.{purpose}@ah.example.com";
    imap = {
      host = "imap.example.com";
      username = "catchall@example.com";
    };
  });

  storeSecretConfig = evaluate {
    imports = [
      (inbound {
        enable = true;
        addressTemplate = "{slug}.{purpose}@ah.example.com";
      })
      (secrets { postmarkBasicAuthFile = "${builtins.storeDir}/0000-leaked-secret"; })
    ];
  };

  doubleSourceConfig = evaluate {
    imports = [
      multiTenantPostgres
      (inbound {
        enable = true;
        mailDomain = "mail.example.com";
      })
      (secrets {
        loginMailKeyFile = "/run/secrets/inbound-login-mail-key";
        fromEnvironmentFile = [ "AH_INBOUND_LOGIN_MAIL_KEY" ];
      })
    ];
  };

  disabledWithOptionsConfig = evaluate (inbound {
    mailDomain = "mail.example.com";
  });

  disabledWithLimitsConfig = evaluate (inbound {
    maxMessageBytes = 1048576;
  });

  relativeSecretConfig = evaluate {
    imports = [
      (inbound {
        enable = true;
        addressTemplate = "{slug}.{purpose}@ah.example.com";
      })
      (secrets { adapterKeysFile = "secrets/inbound-email-keys"; })
    ];
  };

  # SQLite, no secretsFile: nothing for fromEnvironmentFile to refer to.
  envFileMissingConfig = evaluate {
    imports = [
      (inbound {
        enable = true;
        addressTemplate = "{slug}.{purpose}@ah.example.com";
      })
      (secrets { fromEnvironmentFile = [ "AH_INBOUND_EMAIL_KEYS" ]; })
    ];
  };

  # -- Evaluation-time expectations ----------------------------------------

  expectFailure =
    name: config: needle:
    let
      failed = failedAssertions config;
    in
    lib.optional (
      !lib.any (m: lib.hasInfix needle m) failed
    ) "${name}: expected a failed assertion containing '${needle}', got: ${builtins.toJSON failed}";

  expectNoFailure =
    name: config:
    let
      failed = failedAssertions config;
    in
    lib.optional (failed != [ ]) "${name}: unexpected failed assertions: ${builtins.toJSON failed}";

  evalProblems =
    expectNoFailure "default" defaultConfig
    ++ expectNoFailure "mail-domain" mailDomainConfig
    ++ expectNoFailure "address-template" addressTemplateConfig
    ++ expectNoFailure "sqlite-template" sqliteTemplateConfig
    ++ expectNoFailure "real-hosted" realHostedConfig
    ++ expectNoFailure "postgres-env-file" postgresEnvFileConfig
    ++ expectFailure "both" bothConfig "one of mailDomain and addressTemplate"
    ++ expectFailure "neither" neitherConfig "one of mailDomain and addressTemplate"
    ++ expectFailure "postgres-no-key" postgresNoKeyConfig "without AH_INBOUND_LOGIN_MAIL_KEY"
    ++ expectFailure "real-hosted-no-key" realHostedNoKeyConfig "without AH_INBOUND_LOGIN_MAIL_KEY"
    ++ expectFailure "imap-no-password" imapNoPasswordConfig "requires the mailbox password"
    ++ expectFailure "store-secret" storeSecretConfig "outside the Nix store"
    ++ expectFailure "double-source" doubleSourceConfig "choose one source"
    ++ expectFailure "disabled-with-options" disabledWithOptionsConfig "would be ignored"
    ++ expectFailure "disabled-with-limits" disabledWithLimitsConfig "would be ignored"
    ++ expectFailure "relative-secret" relativeSecretConfig "absolute runtime paths"
    ++ expectFailure "env-file-missing" envFileMissingConfig "neither servingSecretsFile"
    ++ lib.optional ((unit defaultConfig) ? LoadCredential) "default: unexpected LoadCredential"
    ++ lib.optional (lib.hasInfix "agent-harbor-access-point-start" (unit sqliteTemplateConfig).ExecStart) "sqlite-template: wrapper used without secret files"
    ++ lib.optional (
      (unit sqliteTemplateConfig) ? LoadCredential
    ) "sqlite-template: unexpected LoadCredential"
    ++ lib.optional (lib.hasInfix "agent-harbor-access-point-start" (unit defaultConfig).ExecStart) "default: ExecStart uses the wrapper"
    ++
      lib.optional
        (
          (unit mailDomainConfig).LoadCredential or [ ] != [
            "ah-inbound-email-keys:/run/secrets/inbound-email-keys"
            "ah-inbound-login-mail-key:/run/secrets/inbound-login-mail-key"
          ]
        )
        "mail-domain: LoadCredential is ${builtins.toJSON ((unit mailDomainConfig).LoadCredential or null)}"
    ++ lib.optional (
      (unit realHostedConfig) ? LoadCredential
    ) "real-hosted: env-file secrets must not add LoadCredential"
    ++ lib.optional (
      (unit realHostedConfig).EnvironmentFile != "/run/agent-harbor/serving.env"
    ) "real-hosted: serving EnvironmentFile changed";

  # -- Build-time checks over the rendered files ---------------------------

  wrapperOf = config: (unit config).ExecStart;

  checkScript = pkgs.writeText "check-inbound-email.py" ''
    import os
    import pathlib
    import subprocess
    import sys
    import tomllib

    problems = []

    def load(path):
        return tomllib.loads(pathlib.Path(path).read_text())

    def expect(name, actual, wanted):
        if actual != wanted:
            problems.append(f"{name}: expected {wanted!r}, got {actual!r}")

    default = load(os.environ["DEFAULT_TOML"])
    expect("default has no [inbound-email]", "inbound-email" in default, False)

    sqlite_template = load(os.environ["SQLITE_TEMPLATE_TOML"])
    expect("sqlite template section", sqlite_template.get("inbound-email"),
           {"address-template": "{purpose}@ah.example.com"})

    real_hosted = load(os.environ["REAL_HOSTED_TOML"])
    expect("real-hosted section", real_hosted.get("inbound-email"),
           {"mail-domain": "mail.agent-harbor.com"})

    # Run the start wrappers with a fake credentials directory; the stub server
    # records its arguments and inbound environment.
    sentinel = "sentinel-secret-value-1f2e3d"
    creds = pathlib.Path("creds")
    creds.mkdir()
    for name in ("ah-inbound-email-keys", "ah-inbound-login-mail-key"):
        (creds / name).write_text(f"{name}-{sentinel}\n")
    # Shell metacharacters must reach the server verbatim (no expansion or
    # word splitting); trailing newlines are stripped, as `echo` writes one.
    tricky = f" {sentinel} $HOME `id` $(id) 'q' \"d\" \\ ; * "
    (creds / "ah-inbound-email-imap-password").write_text(tricky + "\n\n")

    def run_wrapper(wrapper):
        out = pathlib.Path("out.txt")
        env = {"CREDENTIALS_DIRECTORY": str(creds.resolve()),
               "AH_TEST_OUT": str(out.resolve()), "PATH": os.environ["PATH"]}
        subprocess.run([wrapper], env=env, check=True)
        lines = out.read_text().splitlines()
        args = lines[0].removeprefix("ARGS ").split()
        config = args[args.index("--config") + 1]
        variables = dict(line.split("=", 1) for line in lines[1:])
        return config, variables, wrapper

    md_config, md_vars, md_wrapper = run_wrapper(os.environ["MAIL_DOMAIN_WRAPPER"])
    expect("mail-domain section", load(md_config).get("inbound-email"), {
        "mail-domain": "mail.example.com",
        "max-message-bytes": 1048576,
        "signature-window-seconds": 120,
        "adapter-requests-per-minute": 6000,
    })
    expect("mail-domain environment", md_vars, {
        "AH_INBOUND_EMAIL_KEYS": f"ah-inbound-email-keys-{sentinel}",
        "AH_INBOUND_LOGIN_MAIL_KEY": f"ah-inbound-login-mail-key-{sentinel}",
    })

    at_config, at_vars, at_wrapper = run_wrapper(os.environ["ADDRESS_TEMPLATE_WRAPPER"])
    expect("address-template section", load(at_config).get("inbound-email"), {
        "address-template": "agents+{slug}.{purpose}@example.com",
        "imap": {
            "host": "imap.example.com",
            "username": "catchall@example.com",
            "port": 1993,
            "tls": False,
            "recipient-header": "x-original-to",
            "poll-interval-seconds": 60,
        },
    })
    expect("address-template environment", at_vars, {
        "AH_INBOUND_EMAIL_IMAP_PASSWORD": tricky,
    })

    # No secret value, secret path or secret variable in any store file.
    for path in [os.environ["DEFAULT_TOML"], os.environ["SQLITE_TEMPLATE_TOML"],
                 os.environ["REAL_HOSTED_TOML"], md_config, at_config]:
        text = pathlib.Path(path).read_text()
        for needle in (sentinel, "/run/secrets", "AH_INBOUND_"):
            if needle in text:
                problems.append(f"{path} contains {needle!r}")
    for path in [md_wrapper, at_wrapper]:
        text = pathlib.Path(path).read_text()
        for needle in (sentinel, "/run/secrets"):
            if needle in text:
                problems.append(f"{path} contains {needle!r}")

    if problems:
        print("\n".join(problems), file=sys.stderr)
        sys.exit(1)
  '';
in
pkgs.runCommand "ah-access-point-inbound-email-eval-test"
  {
    nativeBuildInputs = [ pkgs.python3 ];
    EVAL_PROBLEMS = lib.concatStringsSep "\n" evalProblems;
    DEFAULT_TOML = configFileOf defaultConfig;
    SQLITE_TEMPLATE_TOML = configFileOf sqliteTemplateConfig;
    REAL_HOSTED_TOML = configFileOf realHostedConfig;
    MAIL_DOMAIN_WRAPPER = wrapperOf mailDomainConfig;
    ADDRESS_TEMPLATE_WRAPPER = wrapperOf addressTemplateConfig;
  }
  ''
    if [ -n "$EVAL_PROBLEMS" ]; then
      printf '%s\n' "$EVAL_PROBLEMS" >&2
      exit 1
    fi
    python3 ${checkScript}
    touch "$out"
  ''
