# opencode-baseline.nix
#
# Packages the OFFICIAL AVX2-free ("baseline") OpenCode release binary so it
# runs on hosts without AVX2/BMI2 (e.g. Xeon E5-2650: AVX only). The default
# nixpkgs `opencode` ships the AVX2 Bun target, which SIGILLs on a BMI2 `shlx`
# on this host.
#
# We do NOT build Bun/OpenCode from source; we consume the prebuilt baseline
# artifact from the release page and repair its ELF interpreter/rpath with
# autoPatchelfHook so it runs directly as `opencode --version`.
#
# Usage (standalone, uncommitted):
#   nix-build ./nix/package-sets/opencode-baseline.nix (repo)
#   ./result/bin/opencode --version   # -> 1.14.31
#
# It exposes both `bin/opencode` and `bin/opencode-local` (the name the test
# harness resolves via which::which("opencode-local")).

{
  pkgs ? import <nixpkgs> { },
  version ? "1.14.31",
  # sha256-vAyJ9m8W6XCFp/h8EhqmdCFFlFhNorqXJdUpbyH27J0= is for v1.14.31.
  # For v1.17.9 use URL below and re-fetch the hash with `nix hash file`.
  hash ? "sha256-vAyJ9m8W6XCFp/h8EhqmdCFFlFhNorqXJdUpbyH27J0=",
}:

pkgs.stdenv.mkDerivation (finalAttrs: {
  pname = "opencode-baseline";
  inherit version;

  src = pkgs.fetchurl {
    # v1.14.31: proven-working baseline on this host.
    # v1.17.9:  https://github.com/anomalyco/opencode/releases/download/v1.17.9/opencode-linux-x64-baseline.tar.gz
    url = "https://github.com/anomalyco/opencode/releases/download/v${finalAttrs.version}/opencode-linux-x64-baseline.tar.gz";
    inherit hash;
  };

  sourceRoot = ".";

  nativeBuildInputs = [
    pkgs.autoPatchelfHook
  ];

  # The baseline Bun binary is dynamically linked against glibc-family libs
  # only (libc/libpthread/libdl/libm + ld-linux). autoPatchelfHook rewrites the
  # /lib64 interpreter to the Nix glibc loader and sets an rpath into the Nix
  # glibc + gcc runtime.
  buildInputs = [
    pkgs.stdenv.cc.cc.lib # gcc runtime (libgcc_s, libstdc++)
    pkgs.glibc
  ];

  dontConfigure = true;
  dontBuild = true;
  # CRITICAL: this is a Bun single-file executable — the JS bundle is appended
  # after the ELF. `strip` mangles that trailing payload (the binary then reads
  # a stale embedded fallback version, e.g. 1.3.13, instead of 1.14.31). Disable
  # every stripping/fixup that rewrites the file body.
  dontStrip = true;
  dontPatchELF = true; # we let autoPatchelfHook do interpreter/rpath only

  installPhase = ''
    runHook preInstall
    install -Dm755 opencode "$out/bin/opencode"
    # Harness-facing alias (which::which("opencode-local")).
    ln -s opencode "$out/bin/opencode-local"
    runHook postInstall
  '';

  # autoPatchelfHook runs in postFixup; nothing else needed.

  meta = with pkgs.lib; {
    description = "Official AVX2-free (baseline) OpenCode CLI, ELF-patched for Nix";
    homepage = "https://github.com/anomalyco/opencode";
    platforms = [ "x86_64-linux" ];
    mainProgram = "opencode";
  };
})
