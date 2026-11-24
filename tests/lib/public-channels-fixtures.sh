# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words retar
# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154
# (SC2034: the fixture names are used by the sourcing tests; SC2154: `work` and
# `recorded` are set by the sourcing test.)
#
# Scenario helpers shared by the tests of the public-channel probe
# (tests/check-public-channels-test) and of the release gate built on it
# (tests/public-channels-gate-test): fixture file names, and `scenario`, which
# copies the REAL responses recorded on 2026-11-13 into $W and repairs every
# recorded defect so the whole set is current at 0.6.17.
#
# Source it after setting `root`, `recorded` (the recorded fixture directory)
# and `work` (a scratch directory), and after sourcing
# scripts/lib/public-channels.sh.

key() { pc_fixture_key "$1"; }
HEAD_ALIAS_MAC_TAR="$(key "$PC_DOWNLOADS_URL/macos/latest/ah-macos-arm64.tar.gz").head"
HEAD_ALIAS_DMG="$(key "$PC_DOWNLOADS_URL/macos/latest/AgentHarbor-latest-arm64.dmg").head"
HEAD_VER_DMG="$(key "$PC_DOWNLOADS_URL/macos/v0.6.17/AgentHarbor-0.6.17-arm64.dmg").head"
HEAD_ALIAS_LINUX="$(key "$PC_DOWNLOADS_URL/linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz").head"
HEAD_VER_LINUX="$(key "$PC_DOWNLOADS_URL/linux/v0.6.17/agent-harbor-portable-0.6.17-x86_64-linux.tar.gz").head"
HEAD_INTEL_DMG="$(key "$PC_DOWNLOADS_URL/macos/latest/AgentHarbor-latest-x86_64.dmg").head"
HEAD_INTEL_TAR="$(key "$PC_DOWNLOADS_URL/macos/v0.6.17/ah-macos-x86_64.tar.gz").head"
WEBSITE_BODY="$(key "$PC_WEBSITE_URL").body"
WEBSITE_LINK_HEAD="$(key "https://github.com/agent-harbor/agent-harbor/releases/latest").head"
REPO_HEAD="$(key "$PC_RELEASE_REPO_LATEST_URL").head"
APT_BODY="$(key "$PC_APT_URL/dists/stable/main/binary-amd64/Packages").body"
YUM_REPOMD="$(key "$PC_YUM_URL/repodata/repomd.xml").body"
YUM_PRIMARY="$(key "$PC_YUM_URL/repodata/25c4223ac8efcd5c2bf10fd692051a15bdb33b74d7a52b8f9db8ebbf8cdf1ca1-primary.xml.zst").body"
# The Arch database pacman fetches (and the probe reads), and repo-add's name
# for the same bytes, which is all the repository served on 2026-11-13.
ARCH_BODY="$(key "$PC_ARCH_URL/x86_64/agent-harbor.db").body"
ARCH_HEAD="$(key "$PC_ARCH_URL/x86_64/agent-harbor.db").head"
ARCH_TGZ_BODY="$(key "$PC_ARCH_URL/x86_64/agent-harbor.db.tar.gz").body"
ARCH_TGZ_HEAD="$(key "$PC_ARCH_URL/x86_64/agent-harbor.db.tar.gz").head"
APK_BODY="$(key "$PC_APK_URL/v3.19/main/x86_64/APKINDEX.tar.gz").body"
TAP_HEAD="$(key "$PC_TAP_RELEASES_URL").head"
FORMULA_BODY="$(key "$PC_TAP_RAW_URL/Formula/agent-harbor.rb").body"
FORMULA_HEAD="$(key "$PC_TAP_RAW_URL/Formula/agent-harbor.rb").head"
CASK_URL="$PC_TAP_RAW_URL/Casks/agent-harbor.rb"
CASK_BODY="$(key "$CASK_URL").body"
CASK_HEAD="$(key "$CASK_URL").head"
INSTALL_BODY="$(key "$PC_INSTALL_URL").body"
NIX_BODY="$(key "$PC_NIXPKGS_PACKAGE_URL").body"

# scenario NAME: fresh copy of the recorded fixtures with the real defects
# repaired (the "current" state), in $W.
W=""
scenario() {
  W="${work}/$1"
  rm -rf "${W:?}"
  cp -R "$recorded" "$W"
  repair_all
}

# Edit helpers operating on $W.
sub() { # sub FILE SED-EXPRESSION
  sed -i.bak -e "$2" "${W}/$1" && rm -f "${W:?}/${1:?}.bak"
}
redirect_head() { # redirect_head FILE TAG: a real-shaped 302 to a release tag
  printf 'HTTP/2 302 \ncontent-type: text/html; charset=utf-8\nlocation: https://github.com/agent-harbor/x/releases/tag/%s\ncontent-length: 0\n' "$2" >"${W}/$1"
}
# Rewrite the members of a gzip tar in place, keeping their names.
retar_edit() { # retar_edit ARCHIVE-FILE SED-EXPR
  local d
  d="$(mktemp -d "${work}/retar.XXXXXX")"
  (cd "$d" && tar -xzf "${W}/$1" && find . -type f -exec sed -i.bak -e "$2" {} + && find . -name '*.bak' -delete &&
    find . -mindepth 1 -maxdepth 1 -printf '%P\0' | xargs -0 tar -czf "${W}/$1")
  rm -rf "${d:?}"
}
zst_edit() { # zst_edit FILE SED-EXPR
  zstd -dc -- "${W}/$1" | sed -e "$2" | zstd -q -f -o "${W}/$1"
}

# repair_all: bring every recorded defect to its target state so that the
# whole fixture set is current at 0.6.17 and PKG-AREQ4 clean.
repair_all() {
  # website: the release link redirects to the tag, and the page says Apple Silicon
  redirect_head "$WEBSITE_LINK_HEAD" v0.6.17
  printf '<p>Agent Harbor for macOS: Apple Silicon only.</p>\n' >>"${W}/${WEBSITE_BODY}"
  redirect_head "$REPO_HEAD" v0.6.17
  # APT and YUM: no stale 1.0 packages
  sub "$APT_BODY" 's/^Version: 1\.0$/Version: 0:0.6.17-1/'
  zst_edit "$YUM_PRIMARY" 's/ver="1\.0"/ver="0.6.17"/g'
  # the cask exists and is Apple Silicon only
  printf 'HTTP/2 200 \ncontent-type: text/plain; charset=utf-8\n' >"${W}/${CASK_HEAD}"
  printf 'cask "agent-harbor" do\n  version "0.6.17"\n  sha256 "9bc9dd802e6223a114acff2df8c02afea7840645452ffa8e3836ea145c23cbd7"\n  url "https://github.com/agent-harbor/homebrew-tap/releases/download/v#{version}/AgentHarbor-#{version}-arm64.dmg"\n  depends_on arch: :arm64\nend\n' >"${W}/${CASK_BODY}"
  # Arch: agent-harbor.db published as a regular file, a copy of the
  # .db.tar.gz (scripts/build-arch-repo.sh)
  cp "${W}/${ARCH_TGZ_BODY}" "${W}/${ARCH_BODY}"
  cp "${W}/${ARCH_TGZ_HEAD}" "${W}/${ARCH_HEAD}"
  # install script: no Intel mapping
  sub "$INSTALL_BODY" 's/x86_64-darwin/unsupported-macos-arch/g'
  # nixpkgs package at the release
  sub "$NIX_BODY" 's/^\([[:space:]]*version = "\)0\.6\.16";/\10.6.17";/'
  # PKG-AREQ10 (BPP-M2p): no repository carries the retired agent-harbor-cli,
  # and the tap has no CLI-only formula (raw.githubusercontent.com answers 404)
  drop_retired_cli
  rm -f "${W:?}/${FORMULA_BODY:?}"
  printf 'HTTP/2 404 \ncontent-type: text/plain; charset=utf-8\n' >"${W}/${FORMULA_HEAD}"
}

# drop_retired_cli [INDEX...]: remove agent-harbor-cli from the recorded
# repository indexes in $W (all four when none is named): the APT `Packages`
# paragraph, the YUM primary `<package>` element, the Arch `<name>-<ver>/`
# directory and the apk `P:` paragraph.
drop_retired_cli() {
  local which="${*:-apt yum arch apk}" d
  case " $which " in *" apt "*)
    awk 'BEGIN { RS = ""; ORS = "\n\n" } $0 !~ /(^|\n)Package: agent-harbor-cli(\n|$)/' "${W}/${APT_BODY}" >"${W}/apt.tmp" &&
      mv "${W}/apt.tmp" "${W}/${APT_BODY}"
    ;;
  esac
  case " $which " in *" yum "*)
    zstd -dc -- "${W}/${YUM_PRIMARY}" | awk '
      /<package[ >]/ { block = $0; inside = 1; next }
      inside { block = block "\n" $0; if (/<\/package>/) { inside = 0; if (block !~ /<name>agent-harbor-cli<\/name>/) print block }; next }
      { print }' | zstd -q -f -o "${W}/${YUM_PRIMARY}"
    ;;
  esac
  case " $which " in *" arch "*)
    d="$(mktemp -d "${work}/retar.XXXXXX")"
    (cd "$d" && tar -xzf "${W}/${ARCH_TGZ_BODY}" && rm -rf -- ./agent-harbor-cli-[0-9]* &&
      find . -mindepth 1 -maxdepth 1 -printf '%P\0' | xargs -0 tar -czf "${W}/${ARCH_TGZ_BODY}")
    rm -rf "${d:?}"
    cp "${W}/${ARCH_TGZ_BODY}" "${W}/${ARCH_BODY}"
    ;;
  esac
  case " $which " in *" apk "*)
    d="$(mktemp -d "${work}/retar.XXXXXX")"
    (cd "$d" && tar -xzf "${W}/${APK_BODY}" &&
      awk 'BEGIN { RS = ""; ORS = "\n\n" } $0 !~ /(^|\n)P:agent-harbor-cli(\n|$)/' APKINDEX >APKINDEX.tmp &&
      mv APKINDEX.tmp APKINDEX && find . -mindepth 1 -maxdepth 1 -printf '%P\0' | xargs -0 tar -czf "${W}/${APK_BODY}")
    rm -rf "${d:?}"
    ;;
  esac
}
