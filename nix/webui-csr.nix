# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Hermetic, in-Nix build of the WebUI CSR client bundle (webui/app/dist/client).
#
# This is what makes `nix build .#ah` / `.#ah-rest-server` self-contained: the
# CSR bundle that rust-embed bakes into `ah` (see
# crates/ah-rest-server/src/webui_assets.rs) is produced by Nix here and overlaid
# into the rust workspace source (see `rustWorkspaceSource` in packages.nix),
# rather than depending on an out-of-band `just build-webui-csr-embed` step.
#
# Two derivations, the standard yarn-berry offline pattern:
#   - `webui-csr-deps`: a fixed-output derivation (network allowed) that populates
#     the yarn-berry cache deterministically. Its source is ONLY the dependency
#     manifests (every workspace package.json + yarn.lock + .yarnrc.yml), so it is
#     re-fetched only when dependencies change, not on every source edit.
#   - `webui-csr`: the offline build. It restores the cached deps, runs the exact
#     `webui/app/scripts/build-csr.sh` used everywhere else, and outputs
#     `dist/client`.
#
# The `platform` git submodule is a yarn workspace member, so its package.json
# (deps step) and source (build step) are overlaid from `inputs.platform`, the
# same locked input the rust build uses.

{
  pkgs,
  lib,
  inputs,
}:
let
  nodejs = pkgs.nodejs_22;
  yarn = pkgs.yarn-berry_4;

  rootPackageJson = builtins.fromJSON (builtins.readFile ../package.json);

  # Yarn workspace members (root package.json `workspaces.packages`). `platform`
  # is the git submodule and is overlaid separately from `inputs.platform`.
  workspaceMembers = rootPackageJson.workspaces.packages;
  localMembers = builtins.filter (m: m != "platform") workspaceMembers;

  # Yarn normally fetches only optional native packages compatible with the
  # builder's architecture. A fixed-output cache shared by Linux and Darwin
  # must instead contain the complete set used by all four flake systems.
  # Scope this override to the dependency fetch: the offline CSR build keeps
  # the project's ordinary host-specific linker configuration.
  dependencyArchitecturesRc = ''
    supportedArchitectures:
      os: [linux, darwin]
      cpu: [x64, arm64]
      libc: [glibc, musl]
  '';

  # A fixed-output derivation's store path is determined by its output hash,
  # not by its manifest source. Without this assertion, Nix can substitute an
  # old cache under a stale output hash after yarn.lock changes. The separate
  # source fingerprint makes every dependency or architecture change fail at
  # evaluation until both pins have been reviewed and updated together.
  dependencyManifestFingerprint = builtins.hashString "sha256" (
    builtins.toJSON (
      [
        "package.json\n${builtins.readFile ../package.json}"
        "yarn.lock\n${builtins.readFile ../yarn.lock}"
        ".yarnrc.yml\n${builtins.readFile ../.yarnrc.yml}"
        "platform/package.json\n${builtins.readFile "${inputs.platform}/package.json"}"
        "deps-architectures.yml\n${dependencyArchitecturesRc}"
      ]
      ++ map (m: "${m}/package.json\n${builtins.readFile (../. + "/${m}/package.json")}") localMembers
    )
  );
  # Moved for L10N.T6 (specs/Localization.md, L10N-AREQ4), which adds
  # `messageformat` 4 (the MessageFormat 2 implementation) and `@fluent/langneg`
  # 0.7 to webui/shared/package.json, and its `./l10n` export; then
  # `magic-string` (already in yarn.lock through Vite) for the l10n plugin's
  # source maps. The dependency SET changed and yarn.lock
  # with it, so the fixed-output hash below moved too.
  #
  # Moved before that for the 0.6.19 version bump (the Linux-only v0.6.19 release,
  # operator 2026-12-07), which rewrites the `version` field of every
  # workspace member's package.json. No dependency changed and yarn.lock is
  # untouched, so the fixed-output hash below did not move. The platform input
  # moved with the same bump, to 863cec96, which changes only its Cargo.lock,
  # so platform/package.json is unchanged too.
  #
  # Moved before that for PKG-AREQ5 (specs/Packaging.md), which pins `electron` 41.10.7 in
  # electron-app/package.json (from 33.4.11) and sets `engines.node` to
  # ">=20.19.0" in js-libs/sdk, packages/workflow-sdk and
  # js-libs/milestones-file. The Electron pin changes yarn.lock (the `electron`
  # package and its `@electron/get` 5, `@types/node` 24, `undici` closure), so
  # the dependency SET changed and the fixed-output hash below moved with it;
  # the `engines` edits alone would not have moved it.
  #
  # Moved before that for the VS Code extension's `Agent Harbor: Resume
  # Session` command, which adds a `contributes.commands` entry, a
  # `contributes.menus` entry and an activation event to
  # ide-plugins/vscode/package.json. No dependency
  # changed and yarn.lock is untouched, so the fixed-output hash below did not
  # move.
  #
  # Moved before that for the 0.6.17 version bump, which rewrites the `version` field of
  # every workspace member's package.json. No dependency changed and yarn.lock
  # is untouched, so the fixed-output hash below did not move. The platform
  # input moved with the same bump, to a commit that changes only its
  # Cargo.lock, so platform/package.json is unchanged too.
  #
  # Moved before that for the Electron build fix that added a
  # `build:electron` script and
  # dropped `|| true` from `build:dev` in electron-app/package.json. Another
  # `scripts`-only edit: the dependency SET and yarn.lock are unchanged, so the
  # fixed-output hash below did not move, for the reason given next.
  #
  # Moved before that for db609145a3 (`feat(electron): add the Health window with per-issue
  # fix actions`), which edited two `scripts` entries in
  # electron-app/package.json -- `build` and `build:dev` swap
  # `electron-builder` for a second `vite build --config
  # vite.onboarding.config` -- without a repin, and so broke evaluation on
  # `agents`.
  #
  # The review this assertion exists to force, and its answer this time: the
  # dependency SET is UNCHANGED. The fingerprint above hashes each manifest in
  # full, so a `scripts` edit moves it; yarn.lock is untouched, and the
  # offline cache's content follows resolutions, not scripts, so the
  # fixed-output hash below correctly did NOT move with this pin. The same
  # was true of the previous move, db609145a3 (the Health window's `build`
  # and `build:dev` edits).
  #
  # Contrast the previous move, bd442f4bee, which added `@electron/fuses`
  # (^1.8.0) to electron-app's devDependencies: there the SET changed, so the
  # cache's content changed and the fixed-output hash moved with the pin.
  #
  # `scripts/hooks/check-webui-deps-fingerprint.py` recomputes this value at
  # commit time, and the `webui-deps-pin` pre-push hook evaluates it for the
  # pushed commit, so the next such change is refused there; both name
  # `just repin-webui-deps`, which moves every pin in one step.
  # Moved for the 0.6.29 version bump (the 0.6.29 clean public build,
  # 2026-12-14), as for 0.6.28: the bump rewrites the `version` field of every
  # workspace member's package.json, no dependency changed and yarn.lock is
  # untouched, so the fixed-output hash below did not move. The platform input
  # moved with it, to 9c906036, which changes only its Cargo.lock.
  #
  # Moved for the Infinite-Canvas Session Replay M0-M3 integration
  # (2026-12-16): added workspace member `webui/canvas-replay` whose
  # dependencies are already satisfied by the existing Yarn cache, so the
  # fixed-output cache hash below did not move.
  #
  # Moved for ICSR M5 (2026-12-16): added `./embed` subpath export and
  # `build:static` script to `webui/canvas-replay/package.json`. No dependency
  # changed and `yarn.lock` is untouched, so the fixed-output cache hash below
  # did not move.
  #
  expectedDependencyManifestFingerprint = "ebf18a48f1ddec45f1184dc957a4b8186debb800a48604afc4b0d3264d4283c0";

  # cp commands that place each workspace member's package.json into a staging
  # dir, used to build the deps-only source for the cache FOD.
  copyMemberManifests = lib.concatMapStringsSep "\n" (m: ''
    if [ -f ${../. + "/${m}/package.json"} ]; then
      mkdir -p "$out/${m}"
      cp ${../. + "/${m}/package.json"} "$out/${m}/package.json"
    fi
  '') localMembers;

  # cp commands that place each workspace member's full source tree into the
  # build source. node_modules/dist are gitignored so the flake source excludes
  # them already.
  copyMemberSources = lib.concatMapStringsSep "\n" (m: ''
    if [ -e ${../. + "/${m}"} ]; then
      mkdir -p "$out/$(dirname ${m})"
      cp -a ${../. + "/${m}"} "$out/${m}"
    fi
  '') localMembers;

  # ---- Dependency-resolution source (manifests + lock + yarnrc only) ---------
  # Kept minimal so the expensive network fetch only re-runs when deps change.
  webuiDepsSrc =
    assert lib.assertMsg (dependencyManifestFingerprint == expectedDependencyManifestFingerprint)
      "WebUI dependency inputs changed: expected fingerprint ${expectedDependencyManifestFingerprint}, got ${dependencyManifestFingerprint}; run `just repin-webui-deps` to repin the fingerprint and fixed-output cache together";
    pkgs.runCommandLocal "ah-webui-deps-src" { } ''
      mkdir -p "$out"
      cp ${../package.json} "$out/package.json"
      cp ${../yarn.lock} "$out/yarn.lock"
      cp ${../.yarnrc.yml} "$out/.yarnrc.yml"
      chmod u+w "$out/.yarnrc.yml"
      printf '\n%s\n' ${lib.escapeShellArg dependencyArchitecturesRc} >> "$out/.yarnrc.yml"
      ${copyMemberManifests}
      # platform submodule workspace member manifest
      mkdir -p "$out/platform"
      cp ${inputs.platform}/package.json "$out/platform/package.json"
      cp -a ${../.yarn} "$out/.yarn"
      chmod -R u+w "$out"
    '';

  # ---- Full build source (all workspace sources + platform overlay) ----------
  webuiBuildSrc = pkgs.runCommandLocal "ah-webui-build-src" { } ''
    mkdir -p "$out"
    cp ${../package.json} "$out/package.json"
    cp ${../yarn.lock} "$out/yarn.lock"
    cp ${../.yarnrc.yml} "$out/.yarnrc.yml"
    # Root TS configs that workspace tsconfigs extend (the bare tsconfig.json is
    # not git-tracked, so it is intentionally not referenced here).
    cp ${../tsconfig.base.json} "$out/tsconfig.base.json"
    cp ${../tsconfig.eslint.json} "$out/tsconfig.eslint.json"
    cp -a ${../.yarn} "$out/.yarn"
    ${copyMemberSources}
    # `webui/app/scripts/build-csr.sh` hard-requires this checkout-scoped mutex
    # at `../../scripts/webui-build-lock.sh` and invokes it unconditionally, so
    # without it the builder dies with exit 127 ("No such file or directory")
    # before any bundling happens. It lives outside every workspace member, so
    # `copyMemberSources` above does not bring it in. Copied as a single file
    # rather than the whole `scripts/` tree so unrelated script edits do not
    # invalidate this derivation.
    #
    # The mutex is inert here — each Nix build already gets a private tree, so
    # there is no concurrent writer to serialize against — but keeping the file
    # present means `build-csr.sh` stays identical inside and outside Nix.
    mkdir -p "$out/scripts"
    cp ${../scripts/webui-build-lock.sh} "$out/scripts/webui-build-lock.sh"
    # Repo-root data files the shared WebUI library imports as `?raw` text
    # (`../../../../assets/<name>.json` from webui/shared/src/lib). They live
    # outside every workspace member, so `copyMemberSources` does not bring
    # them in, and without them the SSR router build fails with `Could not
    # resolve "../../../../assets/model-names.json?raw"` (release dry run
    # 44838349318, Electron Linux x64). Copied file by file, like the mutex
    # above, so unrelated edits under assets/ do not invalidate this
    # derivation. tests/webui-csr-assets-contract keeps this list in step with
    # the imports.
    mkdir -p "$out/assets"
    cp ${../assets/activity-presentation.json} "$out/assets/activity-presentation.json"
    cp ${../assets/model-names.json} "$out/assets/model-names.json"
    # The UI kit (specs/Design-System/UI-Kit.md): WebUI modules import its built
    # stylesheets (`assets/ui-kit/built/*.css?raw|?inline`, and app.tsx's
    # side-effect imports) and the plugin host's client runtime, bundled
    # through LivePluginPanels, imports its chart module
    # (`assets/ui-kit/ah-chart.js`). Copied as the whole directory, not file by
    # file, so a new kit file the WebUI starts importing is already present;
    # tests/webui-csr-assets-contract accepts a directory copy as covering
    # every file under it.
    cp -a ${../assets/ui-kit} "$out/assets/ui-kit"
    # The WebUI's localization tree (specs/Localization.md § Namespaces): the
    # l10n Vite plugin reads webui/l10n/namespaces.json when the WebUI's Vite
    # config loads and compiles the PO catalogs under it, so a build without it
    # fails at config load. It is data outside every workspace member, so
    # `copyMemberSources` does not bring it in; tests/webui_csr_deps_contract.py
    # requires this copy.
    cp -a ${../webui/l10n} "$out/webui/l10n"
    # platform submodule workspace member (full source)
    cp -a ${inputs.platform} "$out/platform"
    chmod -R u+w "$out"
  '';

  # ---- Offline yarn cache (fixed-output derivation; network allowed) ---------
  webui-csr-deps = pkgs.stdenv.mkDerivation {
    name = "ah-webui-csr-deps";
    src = webuiDepsSrc;
    nativeBuildInputs = [
      yarn
      nodejs
      pkgs.cacert
    ];
    dontConfigure = true;
    buildPhase = ''
      runHook preBuild
      export HOME="$(mktemp -d)"
      export YARN_ENABLE_TELEMETRY=0
      export YARN_ENABLE_GLOBAL_CACHE=false
      export YARN_CACHE_FOLDER="$out"
      # Populate the cache for the entire workspace. skip-build avoids running
      # package postinstall scripts (which is where network downloads such as
      # Playwright browsers happen); platform-specific native binaries arrive as
      # ordinary optional dependency packages, so the build step still works.
      yarn install --immutable --mode=skip-build
      runHook postBuild
    '';
    dontInstall = true;
    dontFixup = true;
    outputHashMode = "recursive";
    outputHashAlgo = "sha256";
    # Hash of the populated yarn-berry cache for the whole workspace. Recompute
    # it with the fingerprint whenever yarn.lock or any workspace dependency set
    # changes: `just repin-webui-deps` does both (it builds this with
    # lib.fakeHash and pins the reported value).
    outputHash = "sha256-JEYOUV4LMbZcKC5mtNx6qiB+YlQlqmI/IHymJkG2F4c=";
  };

  # ---- The CSR bundle (offline build) ----------------------------------------
  webui-csr = pkgs.stdenv.mkDerivation {
    name = "ah-webui-csr";
    src = webuiBuildSrc;
    nativeBuildInputs = [
      yarn
      nodejs
    ];
    dontConfigure = true;
    buildPhase = ''
      runHook preBuild
      export HOME="$(mktemp -d)"
      export YARN_ENABLE_TELEMETRY=0
      export YARN_ENABLE_GLOBAL_CACHE=false
      # Copy the read-only cache to a writable location for yarn.
      cp -r ${webui-csr-deps} ./.yarn-cache
      chmod -R u+w ./.yarn-cache
      export YARN_CACHE_FOLDER="$PWD/.yarn-cache"
      export YARN_ENABLE_NETWORK=false
      yarn install --immutable --mode=skip-build

      # Run the exact CSR build used by every other channel.
      ( cd webui/app && bash scripts/build-csr.sh )
      runHook postBuild
    '';
    installPhase = ''
      runHook preInstall
      if [ ! -f webui/app/dist/client/index.html ]; then
        echo "ERROR: CSR build did not produce webui/app/dist/client/index.html" >&2
        exit 1
      fi
      mkdir -p "$out"
      cp -a webui/app/dist/client/. "$out/"
      runHook postInstall
    '';
    dontFixup = true;
  };
in
{
  inherit webui-csr-deps webui-csr;
  # Shared with nix/macos-app.nix, whose Electron main/renderer build runs in
  # the same yarn workspace offline from the same fixed-output cache. Exporting
  # them adds no derivation and leaves the two above unchanged.
  inherit nodejs yarn webuiBuildSrc;
  # Both pins and the evaluated fingerprint, readable WITHOUT tripping the
  # assertion above: `scripts/repin-webui-deps.sh` repins from them, and the
  # `webui-deps-pin` pre-push hook compares them, so a push that moves an
  # input without a repin fails in seconds instead of at a downstream build.
  dependencyPins = {
    fingerprint = dependencyManifestFingerprint;
    expectedFingerprint = expectedDependencyManifestFingerprint;
    cacheHash = webui-csr-deps.outputHash;
  };
}
