# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Tools for the reference AWS module's local checks
# (contrib/terraform/aws-session-provisioning/tests/run.sh):
#
#   $out/bin/terraform   Terraform with the AWS and archive providers baked in,
#                        so `terraform init` never reaches the registry.
#   $out/bin/python      Python with boto3, Moto (the AWS API emulator the
#                        reaper and the plans run against) and principalmapper
#                        (the local IAM policy evaluator, see
#                        tests/test_module_policies.py for why this one).
#   $out/bin/ip          iproute2, to bring up loopback inside the test's
#                        private network namespace.
#   $out/mint-env/bin    bash, coreutils, sed and openssl: the whole PATH the
#                        minting script runs with in its test.
#
# Build with: nix-build contrib/terraform/aws-session-provisioning/tests/tools.nix
# cspell:ignore foldl pmapper principalmapper pydot
{
  system ? builtins.currentSystem,
  pkgs ?
    let
      # The repository's flake-locked nixpkgs, resolved without evaluating the
      # root flake (the same approach as tests/mock-cloud/mocks.nix).
      lock = builtins.fromJSON (builtins.readFile ../../../../flake.lock);
      rootNixpkgsInput = lock.nodes.${lock.root}.inputs.nixpkgs;
      nixpkgsNode =
        if builtins.isList rootNixpkgsInput then
          builtins.foldl' (
            nodeName: inputName: lock.nodes.${nodeName}.inputs.${inputName}
          ) lock.root rootNixpkgsInput
        else
          rootNixpkgsInput;
      nixpkgsSource = builtins.fetchTree lock.nodes.${nixpkgsNode}.locked;
    in
    import nixpkgsSource {
      inherit system;
      # Terraform is BUSL-1.1, which nixpkgs classes as unfree. Allow only it.
      config.allowUnfreePredicate = pkg: (pkg.pname or "") == "terraform";
    },
}:
let
  terraform = pkgs.terraform.withPlugins (p: [
    p.hashicorp_aws
    p.hashicorp_archive
  ]);

  # NCC Group's Principal Mapper, for its local IAM policy evaluation
  # (principalmapper/querying/local_policy_simulation.py and
  # query_interface.local_check_authorization_full). It is not packaged in
  # nixpkgs; 1.1.5 is its latest release (AGPL-3.0, the licence of this
  # repository).
  principalmapper = pkgs.python3Packages.buildPythonPackage rec {
    pname = "principalmapper";
    version = "1.1.5";
    pyproject = true;
    src = pkgs.fetchPypi {
      inherit pname version;
      hash = "sha256-BMudz/DMUS30cUs8TqY6JhAB8nH5XIpFOygFKQxXu8I=";
    };
    # 1.1.5 imports the ABCs from `collections`, which Python 3.10 removed
    # (https://docs.python.org/3/whatsnew/3.10.html#removed); the upstream
    # source moved to `collections.abc` after the release.
    postPatch = ''
      substituteInPlace principalmapper/util/case_insensitive_dict.py \
        --replace-fail "from collections import Mapping, MutableMapping, OrderedDict" \
                       "from collections import OrderedDict; from collections.abc import Mapping, MutableMapping"
    '';
    # 1.1.5 answers "no match" for StringNotLike when the key is absent, unlike
    # AWS (and unlike its own StringNotEquals and ArnNot*): a negated operator
    # matches a missing key. The boundary's deadline check relies on that.
    # tests/test_module_policies.py checks the patched behaviour.
    patches = [ ./principalmapper-string-not-like-missing-key.patch ];
    build-system = [ pkgs.python3Packages.setuptools ];
    dependencies = with pkgs.python3Packages; [
      botocore
      packaging
      python-dateutil
      pydot
    ];
    doCheck = false;
    pythonImportsCheck = [ "principalmapper.querying.query_interface" ];
  };

  python = pkgs.python3.withPackages (ps: [
    ps.boto3
    ps.moto
    ps.flask
    ps.flask-cors
    ps.werkzeug
    principalmapper
  ]);

  mintEnv = pkgs.buildEnv {
    name = "aws-session-provisioning-mint-env";
    paths = [
      pkgs.bash
      pkgs.coreutils
      pkgs.gnused
      pkgs.openssl
    ];
  };
in
pkgs.runCommand "aws-session-provisioning-test-tools" { } ''
  mkdir -p $out/bin
  ln -s ${mintEnv} $out/mint-env
  ln -s ${terraform}/bin/terraform $out/bin/terraform
  ln -s ${python}/bin/python3 $out/bin/python
  ln -s ${pkgs.iproute2}/bin/ip $out/bin/ip
''
