# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Mock cloud-API services for the host-process wire-shape harness
# (tests/mock-cloud/run.sh). Unlike the SC15 Incus harness — which is
# reserved for real substrates that run actual agent sessions (k3s,
# Nomad, OpenStack-real) — the cloud-adapter *mock* lanes only verify
# that the SC13 adapters emit the correct create-VM request + BI1
# carrier. That needs nothing more than the mock servers running as
# ordinary host processes, so we expose them here:
#
#   $out/bin/moto-python   — python with Moto's server extra (AWS EC2)
#   $out/bin/wiremock-java  — JRE to run the wiremock jar
#   $out/share/wiremock-standalone.jar
#
# Build with: nix-build tests/mock-cloud/mocks.nix
{
  system ? builtins.currentSystem,
  pkgs ?
    let
      # Resolve the repository's flake-locked nixpkgs without evaluating the
      # root flake.  Evaluating the whole input graph here would unnecessarily
      # touch product-only inputs (including the private platform source), while
      # importing <nixpkgs> would make this CI fixture depend on ambient
      # NIX_PATH state.
      lock = builtins.fromJSON (builtins.readFile ../../flake.lock);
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
    import nixpkgsSource { inherit system; },
}:
let
  motoEnv = pkgs.python3.withPackages (ps: [
    ps.moto
    ps.flask
    ps.flask-cors
    ps.werkzeug
  ]);
  wiremockJar = pkgs.fetchurl {
    url = "https://repo1.maven.org/maven2/org/wiremock/wiremock-standalone/3.10.0/wiremock-standalone-3.10.0.jar";
    sha256 = "sha256-MnACoA2dXdV4ObCsRPIxBoxiSu5aGmw4bhjnCXQ0Ghk=";
  };
in
pkgs.runCommand "mock-cloud-tools" { } ''
  mkdir -p $out/bin $out/share
  ln -s ${motoEnv}/bin/python $out/bin/moto-python
  ln -s ${pkgs.jre}/bin/java $out/bin/wiremock-java
  ln -s ${wiremockJar} $out/share/wiremock-standalone.jar
''
