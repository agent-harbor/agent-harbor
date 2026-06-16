# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — common NixOS module shared by every role.
#
# Provides:
# - SSH access for the harness driver (uses an `ah_harness_admin`
#   key minted by `run.sh` at startup).
# - Time + DNS + journald basics.
# - The `ah` binary itself (built from this checkout via
#   `flake.nix#packages.x86_64-linux.ah` — see the flake for the
#   actual derivation).

{
  config,
  pkgs,
  lib,
  ...
}:

{
  # All harness instances run x86_64-linux for the moment.
  nixpkgs.hostPlatform = lib.mkDefault "x86_64-linux";

  # Bare minimum boot.
  boot.isContainer = lib.mkDefault true;
  boot.kernelParams = [ "console=ttyS0" ];

  system.stateVersion = "26.05";

  # SSH from the harness driver.
  services.openssh = {
    enable = true;
    settings = {
      PermitRootLogin = "no";
      PasswordAuthentication = false;
    };
  };

  users.users.ah-harness-admin = {
    isNormalUser = true;
    extraGroups = [ "wheel" ];
    openssh.authorizedKeys.keys = [
      # Replaced at cluster-bringup time by run.sh; this default
      # is intentionally invalid so a forgotten run.sh doesn't
      # leave a usable key in the image.
      "ssh-ed25519 AAAAREPLACED_BY_RUN_SH"
    ];
  };

  security.sudo.wheelNeedsPassword = false;

  # Bring `ah` into the system closure. The flake's
  # `packages.x86_64-linux.ah` is the canonical source.
  environment.systemPackages = with pkgs; [
    ah
    curl
    jq
    iputils
    htop
  ];

  # Quieter logs in CI; the harness scrapes journalctl on failure.
  services.journald.extraConfig = ''
    Storage=volatile
    SystemMaxUse=128M
  '';

  # Resolver — the Incus daemon's built-in DNS hands out
  # `<instance>.lxd` records for cross-node lookups.
  networking.useDHCP = lib.mkForce true;
}
