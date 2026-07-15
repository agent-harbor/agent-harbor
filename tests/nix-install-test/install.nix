# Agent Harbor - Cachix-style install expression
# This provides a `nix-env -iA` compatible installation method
#
# Usage:
#   nix-env -iA agent-harbor -f https://your-domain.com/install.nix
#   # or with custom token:
#   NIX_CONFIG="access-tokens = github.com=ghp_xxx" nix-env -iA ah -f https://raw.githubusercontent.com/.../install.nix
#
# By default, this uses the flake (local or remote) for installation.
# Set store paths to use binary cache for faster installs (see just test-nix-install-update).

{
  system ? builtins.currentSystem,
  onlyFromSource ? false,

  # Pre-built store paths - override via --argstr for custom paths
  # Set to a store path to use binary cache, or leave as null to use flake
  x86_64_linux_path ? null,
  aarch64_linux_path ? null,
  x86_64_darwin_path ? null,
  aarch64_darwin_path ? null,
}:

let
  # Binary cache configuration.
  #
  # There is no public Agent Harbor binary cache: the old Cachix cache was
  # migrated to Attic and the public Attic buckets were then decommissioned.
  # Installs fall back to cache.nixos.org + source builds. Set cachixUrl /
  # cachixKey to opt into a private or self-hosted substituter.
  cachixUrl = "";
  cachixKey = "";
  nixpkgsKey = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";

  # Create a fake derivation that points to a pre-built store path
  # This is the same technique Cachix uses for their installer
  mkFakeDerivation =
    attrs: outputs:
    let
      outputNames = builtins.attrNames outputs;
      common =
        attrs
        // outputsSet
        // {
          type = "derivation";
          outputs = outputNames;
        };
      outputToAttrListElement = outputName: {
        name = outputName;
        value = common // {
          inherit outputName;
          outPath = builtins.storePath (builtins.getAttr outputName outputs);
        };
      };
      outputsList = map outputToAttrListElement outputNames;
      outputsSet = builtins.listToAttrs outputsList;
    in
    outputsSet;

  # Build packages set from provided paths, filtering out null paths
  mkPackage =
    systemName: path:
    if path != null then
      (mkFakeDerivation {
        name = "agent-harbor-cli-0.1.0";
        system = systemName;
        meta = {
          description = "Agent Harbor CLI";
          homepage = "https://github.com/blocksense-network/agent-harbor";
          license = "MIT";
          mainProgram = "ah";
        };
      } { out = path; }).out
    else
      null;

  packages = builtins.filterAttrs (n: v: v != null) {
    x86_64-linux.ah = mkPackage "x86_64-linux" x86_64_linux_path;
    aarch64-linux.ah = mkPackage "aarch64-linux" aarch64_linux_path;
    x86_64-darwin.ah = mkPackage "x86_64-darwin" x86_64_darwin_path;
    aarch64-darwin.ah = mkPackage "aarch64-darwin" aarch64_darwin_path;
  };

  # Helper to configure substituters
  configureSubstituters =
    if cachixUrl == "" then
      ''
        No additional binary cache is configured; packages are fetched from
        cache.nixos.org or built from source. To use a private cache, add to
        your nix.conf:

          extra-substituters = <cache-url>
          extra-trusted-public-keys = ${nixpkgsKey} <cache-public-key>
      ''
    else
      ''
        To use the binary cache, ensure your nix.conf includes:

          extra-substituters = ${cachixUrl}
          extra-trusted-public-keys = ${nixpkgsKey} ${cachixKey}

        Or set via environment:
          NIX_CONFIG="extra-substituters = ${cachixUrl} extra-trusted-public-keys = ${nixpkgsKey} ${cachixKey}"
      '';

  # Get package from flake as fallback - try local first, then GitHub
  localFlakePath = ../../.;
  githubFlake = builtins.getFlake "github:blocksense-network/agent-harbor";
  flake =
    if builtins.pathExists (localFlakePath + "/flake.nix") then
      builtins.getFlake (toString localFlakePath)
    else
      githubFlake;
  flakePackage = flake.packages.${system}.ah or flake.legacyPackages.${system}.ah or null;

  # Warning if no pre-built binary exists
  noBinaryWarning =
    system:
    builtins.trace "
No pre-built binary available for ${system}.
Falling back to flake (requires flakes + may need GitHub token for private repos).
${configureSubstituters}" flakePackage;

in

# Export the package for the current system, or fallback to flake
if builtins.hasAttr system packages && !onlyFromSource then
  {
    ah = packages.${system}.ah;
    agent-harbor-cli = packages.${system}.ah;
  }
else if flakePackage != null then
  {
    ah = noBinaryWarning system;
    agent-harbor-cli = noBinaryWarning system;
  }
else
  {
    ah = builtins.throw "No package available for ${system}. Check https://github.com/blocksense-network/agent-harbor for installation options.";
    agent-harbor-cli = builtins.throw "No package available for ${system}. Check https://github.com/blocksense-network/agent-harbor for installation options.";
  }
