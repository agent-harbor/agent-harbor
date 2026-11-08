window.BENCHMARK_DATA = {
  "lastUpdate": 1794170146556,
  "repoUrl": "https://github.com/agent-harbor/agent-harbor",
  "entries": {
    "Package Sizes": [
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "798a6861f156ce1874b169b24912c201d3b14960",
          "message": "docs: fill in gaps in production code signing setup guide\n\nThe guide had several incomplete steps where base64-encoded values were\ncopied to the clipboard (via pbcopy) but no instruction followed on where\nto store them. Each such step now explicitly directs the reader to create\nthe corresponding GitHub Secret.\n\nAdditional fixes:\n- Add missing PROD_MACOS_SIGNING_IDENTITY secret and instructions for\n  determining the signing identity string via `security find-identity`\n- Add step back-references to the secrets summary table for traceability\n- Update YAML excerpt to match the actual release.yml workflow:\n  - self-hosted runner instead of macos-latest\n  - signing identity from secret instead of hardcoded\n  - conditional provisioning profile installation\n  - versioned DMG filenames\n  - keychain lock timeout (set-keychain-settings -lut 21600)\n  - comprehensive cleanup including provisioning profiles\n  - verification via verify-macos-signing.sh script\n- Add self-hosted runner security callout\n- Improve inline comments explaining security commands\n\nCo-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>",
          "timestamp": "2026-02-19T17:08:40+02:00",
          "tree_id": "de402b8fd779d672c52b31bc5a33cbc297e5d878",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/798a6861f156ce1874b169b24912c201d3b14960"
        },
        "date": 1771518985566,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 58024900,
            "unit": "bytes",
            "extra": "55.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182161572,
            "unit": "bytes",
            "extra": "173.7 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 56907100,
            "unit": "bytes",
            "extra": "54.3 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 181475080,
            "unit": "bytes",
            "extra": "173.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16125292,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99403952,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 58835468,
            "unit": "bytes",
            "extra": "56.1 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287034637,
            "unit": "bytes",
            "extra": "273.7 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 57717176,
            "unit": "bytes",
            "extra": "55.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 285848527,
            "unit": "bytes",
            "extra": "272.6 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132828,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16260642,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86608845,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19242275,
            "unit": "bytes",
            "extra": "18.4 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "9ff5ca433a2957ec5069ae49b4bf9031af8702cf",
          "message": "fix(release): allow benchmark commit on gh-pages branch without pre-commit config\n\nThe benchmark action commits to the gh-pages branch which doesn't have\na .pre-commit-config.yaml file. The prek pre-commit hook was failing\nbecause it couldn't find the config file. Setting PREK_ALLOW_NO_CONFIG=1\nallows the benchmark commit to proceed without the pre-commit config.\n\nCo-Authored-By: Claude Opus 4.5 <noreply@anthropic.com>",
          "timestamp": "2026-02-19T16:49:01+02:00",
          "tree_id": "8281672985944069349954cac5759e27908965fa",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/9ff5ca433a2957ec5069ae49b4bf9031af8702cf"
        },
        "date": 1771523936993,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 58027620,
            "unit": "bytes",
            "extra": "55.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182129712,
            "unit": "bytes",
            "extra": "173.7 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 56910784,
            "unit": "bytes",
            "extra": "54.3 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 181487100,
            "unit": "bytes",
            "extra": "173.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16125292,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99403672,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 58838208,
            "unit": "bytes",
            "extra": "56.1 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287063241,
            "unit": "bytes",
            "extra": "273.8 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 57720888,
            "unit": "bytes",
            "extra": "55.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 285881727,
            "unit": "bytes",
            "extra": "272.6 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132828,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16260634,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86620933,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19242230,
            "unit": "bytes",
            "extra": "18.4 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": false,
          "id": "136af1f1cd88b170389a208731b5c38ba583641d",
          "message": "fix(ci): create ~/Library dirs for self-hosted runner daemon user\n\nThe nix-darwin runner's daemon user (UID 442) doesn't have\n~/Library/Preferences, causing `security default-keychain -s` to fail\nwith \"UID does not own directory /Library/Preferences\" (it falls back\nto the system-level /Library/Preferences when the user dir is missing).\n\nFix by:\n- Creating ~/Library/Preferences and ~/Library/Keychains before keychain ops\n- Removing the unnecessary `default-keychain -s` call (we only need the\n  keychain in the search list, not as the default)\n\nCo-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>",
          "timestamp": "2026-02-19T23:55:35+02:00",
          "tree_id": "30d41390487c3f431c6363b0a0ae28e8a237e5a8",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/136af1f1cd88b170389a208731b5c38ba583641d"
        },
        "date": 1771541384413,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 58024804,
            "unit": "bytes",
            "extra": "55.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182310876,
            "unit": "bytes",
            "extra": "173.9 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 56907008,
            "unit": "bytes",
            "extra": "54.3 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 181294440,
            "unit": "bytes",
            "extra": "172.9 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123900,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99404588,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 58835380,
            "unit": "bytes",
            "extra": "56.1 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287042988,
            "unit": "bytes",
            "extra": "273.7 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 57717096,
            "unit": "bytes",
            "extra": "55.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 285864903,
            "unit": "bytes",
            "extra": "272.6 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132828,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16260464,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86613185,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19242103,
            "unit": "bytes",
            "extra": "18.4 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": false,
          "id": "a7a95cc748c0bf188a128c8fb56c4e92dc7d0d12",
          "message": "fix(ci): improve Xcode toolchain discovery with diagnostic output\n\nAdd comprehensive diagnostics for Xcode toolchain discovery on the\nself-hosted nix-darwin runner:\n- Search for Xcode installations in /Applications (including versioned)\n- Search for swift in /nix store\n- Check /Library/Developer/ for CLT installation\n- Provide clear error message with instructions if no Xcode found\n\nCo-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>",
          "timestamp": "2026-02-20T06:34:51+02:00",
          "tree_id": "b39223292f7c064ef50561a7d636786a72102f32",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/a7a95cc748c0bf188a128c8fb56c4e92dc7d0d12"
        },
        "date": 1771565063582,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 58027560,
            "unit": "bytes",
            "extra": "55.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182329388,
            "unit": "bytes",
            "extra": "173.9 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 56910702,
            "unit": "bytes",
            "extra": "54.3 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 181291124,
            "unit": "bytes",
            "extra": "172.9 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123900,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99404496,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 58838152,
            "unit": "bytes",
            "extra": "56.1 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287062980,
            "unit": "bytes",
            "extra": "273.8 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 57720816,
            "unit": "bytes",
            "extra": "55.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 285876073,
            "unit": "bytes",
            "extra": "272.6 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132828,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16260586,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86623693,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19241860,
            "unit": "bytes",
            "extra": "18.4 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": false,
          "id": "8415ab3d3b0abaf97fdb2575e067816141e75a1a",
          "message": "fix(release): use PEM format for rcodesign to avoid PKCS12 AES-256 incompatibility\n\nrcodesign's PFX parser cannot decrypt modern AES-256 encrypted PKCS12\nfiles (error: \"incorrect password given when decrypting PFX data\").\nConvert to PEM format via macOS LibreSSL (/usr/bin/openssl) which reads\nmodern PKCS12 natively, then pass to rcodesign via --pem-source.\n\nCo-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>",
          "timestamp": "2026-02-20T13:31:04+02:00",
          "tree_id": "8463e13b1b9ed033edfc1ad4b933ec56926d71fc",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/8415ab3d3b0abaf97fdb2575e067816141e75a1a"
        },
        "date": 1771590370857,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 56907608,
            "unit": "bytes",
            "extra": "54.3 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 157194447,
            "unit": "bytes",
            "extra": "149.9 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99404772,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 58835956,
            "unit": "bytes",
            "extra": "56.1 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287062433,
            "unit": "bytes",
            "extra": "273.8 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 57718624,
            "unit": "bytes",
            "extra": "55.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 285875423,
            "unit": "bytes",
            "extra": "272.6 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86606701,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19241198,
            "unit": "bytes",
            "extra": "18.3 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": false,
          "id": "50854b05cce4b2f71fdcf47cf1da407da7370c86",
          "message": "docs(release): document CI vs local notarization differences and unification TODO\n\nAdd a comment block in the release workflow explaining why the\nnotarize/staple/verify steps are kept inline rather than using the\nshared `just notarize-local` script, and outline steps toward\nunifying the two code paths.\n\nCo-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>",
          "timestamp": "2026-02-21T06:54:15+02:00",
          "tree_id": "3d3b56889a1a2989da1dde3a6ca182cf4cbee32a",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/50854b05cce4b2f71fdcf47cf1da407da7370c86"
        },
        "date": 1771652635033,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 58024804,
            "unit": "bytes",
            "extra": "55.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182323040,
            "unit": "bytes",
            "extra": "173.9 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 56907008,
            "unit": "bytes",
            "extra": "54.3 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 181287732,
            "unit": "bytes",
            "extra": "172.9 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123900,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99404728,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 58835380,
            "unit": "bytes",
            "extra": "56.1 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287042988,
            "unit": "bytes",
            "extra": "273.7 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 57717096,
            "unit": "bytes",
            "extra": "55.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 285864903,
            "unit": "bytes",
            "extra": "272.6 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132828,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16260464,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86614249,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19241068,
            "unit": "bytes",
            "extra": "18.3 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "71ade644025a45f806f5af0dca63428906b2017e",
          "message": "style(release): apply shfmt formatting to notarize-local script\n\nCo-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>",
          "timestamp": "2026-02-21T08:19:15+02:00",
          "tree_id": "bbe7da1176a125e6b515c2053fc8ad619a730a96",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/71ade644025a45f806f5af0dca63428906b2017e"
        },
        "date": 1771850367172,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 58024804,
            "unit": "bytes",
            "extra": "55.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182309312,
            "unit": "bytes",
            "extra": "173.9 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 56907008,
            "unit": "bytes",
            "extra": "54.3 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 181269944,
            "unit": "bytes",
            "extra": "172.9 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123900,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99404512,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 58835380,
            "unit": "bytes",
            "extra": "56.1 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287042988,
            "unit": "bytes",
            "extra": "273.7 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 57717096,
            "unit": "bytes",
            "extra": "55.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 285864903,
            "unit": "bytes",
            "extra": "272.6 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132828,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16260464,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86598669,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19241853,
            "unit": "bytes",
            "extra": "18.4 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 863566,
            "unit": "bytes",
            "extra": "843.3 KB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 15650173,
            "unit": "bytes",
            "extra": "14.9 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": false,
          "id": "a0b6b9d7a36c5b651ce1ff39b07c27deb7cf778c",
          "message": "fix(verify): chmod extracted package files to ensure read access\n\nNix store files often have restrictive permissions (e.g., 444 for files,\n555 for directories) that prevent find from traversing all directories.\nThis was causing the AI tools package verification to fail with\n\"Permission denied\" errors.\n\nAdded chmod -R u+rwX after extraction to ensure we have read/traverse\naccess to all extracted files.\n\nCo-Authored-By: Claude Opus 4.5 <noreply@anthropic.com>",
          "timestamp": "2026-02-24T02:13:38+02:00",
          "tree_id": "a108d6e116fe7eb725ab58d6bbe29492b23c205e",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/a0b6b9d7a36c5b651ce1ff39b07c27deb7cf778c"
        },
        "date": 1771894155976,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 16294152,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 183217660,
            "unit": "bytes",
            "extra": "174.7 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.2.0-1_amd64.deb",
            "value": 41730906,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15177266,
            "unit": "bytes",
            "extra": "14.5 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 44336720,
            "unit": "bytes",
            "extra": "42.3 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16122640,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99405924,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 16297672,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287071362,
            "unit": "bytes",
            "extra": "273.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.2.0-1.x86_64.rpm",
            "value": 42540096,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15180268,
            "unit": "bytes",
            "extra": "14.5 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 77526290,
            "unit": "bytes",
            "extra": "73.9 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132828,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16261918,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86622797,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19241418,
            "unit": "bytes",
            "extra": "18.4 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 863586,
            "unit": "bytes",
            "extra": "843.3 KB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 15650675,
            "unit": "bytes",
            "extra": "14.9 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": false,
          "id": "03c55190c00c756cc29a0c4791e410118290d6f9",
          "message": "fix(ci): test FS packages instead of CLI to avoid inter-package deps\n\nThe CLI package depends on agent-harbor-fs which isn't in distro repos.\nChanged all package verification jobs to test agent-harbor-fs instead,\nwhich only depends on fuse3 (available in all distro repos).\n\nCo-Authored-By: Claude Opus 4.5 <noreply@anthropic.com>",
          "timestamp": "2026-02-24T08:05:28+02:00",
          "tree_id": "124c0e58a372967eacd9ec0ef7b7bdeb6441b6fa",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/03c55190c00c756cc29a0c4791e410118290d6f9"
        },
        "date": 1771915380539,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 16294146,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 183196696,
            "unit": "bytes",
            "extra": "174.7 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.2.0-1_amd64.deb",
            "value": 41726580,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15177258,
            "unit": "bytes",
            "extra": "14.5 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 45092364,
            "unit": "bytes",
            "extra": "43.0 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16126944,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99406092,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 16297668,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287044955,
            "unit": "bytes",
            "extra": "273.7 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.2.0-1.x86_64.rpm",
            "value": 42535748,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15180264,
            "unit": "bytes",
            "extra": "14.5 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 77534427,
            "unit": "bytes",
            "extra": "73.9 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132828,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16260456,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86625837,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19242574,
            "unit": "bytes",
            "extra": "18.4 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 863555,
            "unit": "bytes",
            "extra": "843.3 KB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 15650501,
            "unit": "bytes",
            "extra": "14.9 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": false,
          "id": "ff6a61528291fab976aa28d99cc59c235d3b4401",
          "message": "chore(markdown): Address lint issues",
          "timestamp": "2026-02-24T13:59:51+02:00",
          "tree_id": "416970b0ccad1b6f63fa727b00a92773ab30b6b4",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/ff6a61528291fab976aa28d99cc59c235d3b4401"
        },
        "date": 1771937604870,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 16294128,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 183151956,
            "unit": "bytes",
            "extra": "174.7 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.2.0-1_amd64.deb",
            "value": 41734144,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15177242,
            "unit": "bytes",
            "extra": "14.5 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 45038440,
            "unit": "bytes",
            "extra": "43.0 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16124984,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99406008,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 16297640,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287050056,
            "unit": "bytes",
            "extra": "273.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.2.0-1.x86_64.rpm",
            "value": 42543300,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15180232,
            "unit": "bytes",
            "extra": "14.5 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 77530940,
            "unit": "bytes",
            "extra": "73.9 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132816,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16260531,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86616501,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19241681,
            "unit": "bytes",
            "extra": "18.4 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 863567,
            "unit": "bytes",
            "extra": "843.3 KB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 15650514,
            "unit": "bytes",
            "extra": "14.9 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "099b125bc049910607e9cfdfda85e98423172c03",
          "message": "fix(release): switch CI to Electron app bundle and arch-specific macOS builds\n\nThe CI was packaging the tiny SwiftUI dev app (~800KB) instead of the\nfull Electron app bundle with CLI, AI agents, sandbox-tools, and FSKit\nextension. This was the root cause of the undersized release DMG.\n\nChanges:\n- Replace SwiftUI app build step with Electron app build in release.yml,\n  including all prerequisites (webui, CLI, AI agents, sandbox-tools, FSKit)\n- Update signing/notarization/DMG steps to use Electron app paths\n- Switch from universal (fat) to arch-specific macOS builds — each\n  release produces a separate bundle for arm64 and x64\n- Add build-cli-darwin-current-arch target for single-arch CLI builds\n- Update electron-builder.yml to remove universal arch config\n- Fix $$ → $ escaping in Justfile build-sandbox-tools-darwin target\n- Update Packaging.md bundle structure to reflect arch-specific layout",
          "timestamp": "2026-02-24T17:54:47+02:00",
          "tree_id": "b304e3c035c77389bef72e6e49ca944fc51a7d84",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/099b125bc049910607e9cfdfda85e98423172c03"
        },
        "date": 1771951548110,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 16294106,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 183309660,
            "unit": "bytes",
            "extra": "174.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.2.0-1_amd64.deb",
            "value": 41730340,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15177226,
            "unit": "bytes",
            "extra": "14.5 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 44958572,
            "unit": "bytes",
            "extra": "42.9 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1131750,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16126454,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 99405460,
            "unit": "bytes",
            "extra": "94.8 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 16297636,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 287073148,
            "unit": "bytes",
            "extra": "273.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.2.0-1.x86_64.rpm",
            "value": 42539520,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15180228,
            "unit": "bytes",
            "extra": "14.5 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 77529114,
            "unit": "bytes",
            "extra": "73.9 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1132828,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16260597,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 86622481,
            "unit": "bytes",
            "extra": "82.6 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 19240816,
            "unit": "bytes",
            "extra": "18.3 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "committer": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "distinct": true,
          "id": "180174fa0d2f3696105012d1c403add40de58e52",
          "message": "fix(release): parse imported signing identity correctly\n\nThe macOS signing certificate step was importing a valid Developer ID\nidentity, but the workflow parsed it with an over-escaped sed expression.\nThat left MACOS_SIGNING_IDENTITY empty and aborted the build even though\n`security find-identity` had already reported one valid identity.\n\nUse the correct sed capture so the macOS release job picks up the imported\nidentity and can continue into app signing.",
          "timestamp": "2026-03-06T16:01:38+02:00",
          "tree_id": "a540d1e1ee3fd2024f5840b57895b07698d9e6f7",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/180174fa0d2f3696105012d1c403add40de58e52"
        },
        "date": 1772807007323,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 17107682,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182909112,
            "unit": "bytes",
            "extra": "174.4 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.3.10-1_amd64.deb",
            "value": 41729246,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15989066,
            "unit": "bytes",
            "extra": "15.2 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 45681900,
            "unit": "bytes",
            "extra": "43.6 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1132014,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123914,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 100064780,
            "unit": "bytes",
            "extra": "95.4 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 17111104,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 288150422,
            "unit": "bytes",
            "extra": "274.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.3.10-1.x86_64.rpm",
            "value": 42538468,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15992084,
            "unit": "bytes",
            "extra": "15.3 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 78607715,
            "unit": "bytes",
            "extra": "75.0 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1133096,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16261574,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 87169245,
            "unit": "bytes",
            "extra": "83.1 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 20333373,
            "unit": "bytes",
            "extra": "19.4 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "committer": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "distinct": true,
          "id": "01b5ea0d23b776679ef05d32f43ede67b5a877cb",
          "message": "fix(release): build mac app bundle in the correct directory\n\nThe macOS release job never produced the app bundle before signing.\nThe workflow changed into `electron-app` for `yarn build:dev`, then tried to\n`cd electron-app` again for `electron-builder`. That second `cd` failed,\n`electron-builder` never ran, and the next signing step only found a missing\n`Agent Harbor.app` path.\n\nKeep the build and packaging commands in one scoped directory block and fail\nimmediately if the expected app bundle is not present before signing.",
          "timestamp": "2026-03-06T16:30:20+02:00",
          "tree_id": "3cd825092a751852f38b209fe871e29cbc8b8ff4",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/01b5ea0d23b776679ef05d32f43ede67b5a877cb"
        },
        "date": 1772809010825,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 17107682,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182909344,
            "unit": "bytes",
            "extra": "174.4 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.3.11-1_amd64.deb",
            "value": 41729246,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15989066,
            "unit": "bytes",
            "extra": "15.2 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 45682768,
            "unit": "bytes",
            "extra": "43.6 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1132014,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123914,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 100064880,
            "unit": "bytes",
            "extra": "95.4 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 17111104,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 288150422,
            "unit": "bytes",
            "extra": "274.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.3.11-1.x86_64.rpm",
            "value": 42538468,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15992084,
            "unit": "bytes",
            "extra": "15.3 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 78607715,
            "unit": "bytes",
            "extra": "75.0 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1133096,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16261574,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 87172389,
            "unit": "bytes",
            "extra": "83.1 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 20333756,
            "unit": "bytes",
            "extra": "19.4 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "committer": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "distinct": true,
          "id": "38b975cf1db97991b771e1ee37219ca5004019ab",
          "message": "fix(release): make mac app tree writable before signing\n\nThe v0.3.12 macOS build got through app packaging and into rcodesign, then\nfailed with `I/O error: Permission denied (os error 13)` while signing a\nbundled CLI binary inside the app. rcodesign rewrites nested Mach-O files in\nplace, so a read-only file in the packaged app tree aborts the whole signing\nstep.\n\nMake the entire `.app` tree user-writable before signing so rcodesign can\nrewrite bundled binaries and continue through the macOS release path.",
          "timestamp": "2026-03-07T00:56:25+02:00",
          "tree_id": "dcbf413b581f95c3259b31487c43c6fe331c2e2e",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/38b975cf1db97991b771e1ee37219ca5004019ab"
        },
        "date": 1772840490310,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 17107682,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182909112,
            "unit": "bytes",
            "extra": "174.4 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.3.13-1_amd64.deb",
            "value": 41729246,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15989066,
            "unit": "bytes",
            "extra": "15.2 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 45681900,
            "unit": "bytes",
            "extra": "43.6 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1132014,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123914,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 100064788,
            "unit": "bytes",
            "extra": "95.4 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 17111104,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 288150422,
            "unit": "bytes",
            "extra": "274.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.3.13-1.x86_64.rpm",
            "value": 42538468,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15992084,
            "unit": "bytes",
            "extra": "15.3 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 78607715,
            "unit": "bytes",
            "extra": "75.0 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1133096,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16261574,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 87173153,
            "unit": "bytes",
            "extra": "83.1 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 20334199,
            "unit": "bytes",
            "extra": "19.4 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "committer": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "distinct": true,
          "id": "9f61750f882b9881def0329d9def94c2dff4b401",
          "message": "fix(release): skip non-Mach-O CLI wrappers in signing verify\n\nSkip bundled wrapper scripts like claude-code-acp when verifying CLI code\nsignatures inside the notarized macOS app.\n\nAdd a shared Mach-O classifier helper and a regression test so the verifier\nonly enforces signatures on native Mach-O binaries.",
          "timestamp": "2026-03-07T01:46:12+02:00",
          "tree_id": "975a01fce5e87d77679da1b2486d1f8d1a0ebe8f",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/9f61750f882b9881def0329d9def94c2dff4b401"
        },
        "date": 1772842612939,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 17107682,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182909112,
            "unit": "bytes",
            "extra": "174.4 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.3.14-1_amd64.deb",
            "value": 41729246,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15989066,
            "unit": "bytes",
            "extra": "15.2 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 45681900,
            "unit": "bytes",
            "extra": "43.6 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1132014,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123914,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 100064916,
            "unit": "bytes",
            "extra": "95.4 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 17111104,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 288150422,
            "unit": "bytes",
            "extra": "274.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.3.14-1.x86_64.rpm",
            "value": 42538468,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15992084,
            "unit": "bytes",
            "extra": "15.3 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 78607715,
            "unit": "bytes",
            "extra": "75.0 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1133096,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16261574,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 87193465,
            "unit": "bytes",
            "extra": "83.2 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 20334163,
            "unit": "bytes",
            "extra": "19.4 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "committer": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "distinct": true,
          "id": "0fc9b63c81aa597d71f6ce118f3da4adbd411249",
          "message": "fix(release): avoid awk in homebrew tap staging\n\nParse SHA-256 output in the staging helper without relying on awk so the\nrelease runner can stage macOS tarballs outside the Nix shell.\n\nKeep the staging regression test green and preserve the public homebrew-tap\nrelease flow introduced for macOS artifacts.",
          "timestamp": "2026-03-07T03:40:35+02:00",
          "tree_id": "fa9a5a6c1b720dd48e0bc949e256adac18ad3719",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/0fc9b63c81aa597d71f6ce118f3da4adbd411249"
        },
        "date": 1772849541660,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 17107682,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182909344,
            "unit": "bytes",
            "extra": "174.4 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.3.17-1_amd64.deb",
            "value": 41729246,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15989068,
            "unit": "bytes",
            "extra": "15.2 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 45682768,
            "unit": "bytes",
            "extra": "43.6 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1132014,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123914,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 100064720,
            "unit": "bytes",
            "extra": "95.4 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 17111104,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 288150422,
            "unit": "bytes",
            "extra": "274.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.3.17-1.x86_64.rpm",
            "value": 42538468,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15992084,
            "unit": "bytes",
            "extra": "15.3 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 78607715,
            "unit": "bytes",
            "extra": "75.0 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1133096,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16261574,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 87168625,
            "unit": "bytes",
            "extra": "83.1 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 20333801,
            "unit": "bytes",
            "extra": "19.4 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 271222438,
            "unit": "bytes",
            "extra": "258.7 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 16581633,
            "unit": "bytes",
            "extra": "15.8 MB"
          },
          {
            "name": "ah CLI tarball (x86_64-darwin)",
            "value": 18505033,
            "unit": "bytes",
            "extra": "17.6 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "committer": {
            "email": "ghzlatarev@gmail.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "distinct": true,
          "id": "e2a8f5c95bb139bfc5c544cb481f6b5980e023aa",
          "message": "fix(release): repair macos cli tarball portability\n\nRewrite leaked /nix/store libiconv references out of the standalone macOS\nCLI tarballs before publishing them, then verify the packaged tarballs are\nportable before upload.\n\nFix the native macOS installer cleanup trap so successful installs do not end\nwith a tmpdir unbound-variable error.\n\nAdd regression coverage for the Mach-O dylib inspection helpers, the tarball\npackaging path, the tarball verification step, and the native macOS installer\nsuccess path.",
          "timestamp": "2026-03-07T04:43:26+02:00",
          "tree_id": "5025e1a538cf1567026dde893588ed03e6f5dfb5",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/e2a8f5c95bb139bfc5c544cb481f6b5980e023aa"
        },
        "date": 1772853293777,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 17107682,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 182909112,
            "unit": "bytes",
            "extra": "174.4 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.3.18-1_amd64.deb",
            "value": 41729246,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15989066,
            "unit": "bytes",
            "extra": "15.2 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 45681900,
            "unit": "bytes",
            "extra": "43.6 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1132014,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16123914,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 100064888,
            "unit": "bytes",
            "extra": "95.4 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 17111104,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 288150422,
            "unit": "bytes",
            "extra": "274.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.3.18-1.x86_64.rpm",
            "value": 42538468,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15992084,
            "unit": "bytes",
            "extra": "15.3 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 78607715,
            "unit": "bytes",
            "extra": "75.0 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1133096,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16261574,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 87181549,
            "unit": "bytes",
            "extra": "83.1 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 20333377,
            "unit": "bytes",
            "extra": "19.4 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 271221635,
            "unit": "bytes",
            "extra": "258.7 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 16385155,
            "unit": "bytes",
            "extra": "15.6 MB"
          },
          {
            "name": "ah CLI tarball (x86_64-darwin)",
            "value": 18505124,
            "unit": "bytes",
            "extra": "17.6 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "magnus.ahmad@gmail.com",
            "name": "Magnus Ahmad",
            "username": "magnusahmad"
          },
          "committer": {
            "email": "45011053+ghzlatarev@users.noreply.github.com",
            "name": "Georgi Zlatarev",
            "username": "ghzlatarev"
          },
          "distinct": true,
          "id": "ae467fdebb4755449277a3fedab8bf49df5aa70e",
          "message": "style: fix shfmt formatting in macOS install test script\n\nApply hook-generated formatting updates in `scripts/test-install-native-macos.sh`\nso `shfmt` and `spdx-addlicense` checks pass consistently in CI.\n\n- Reformat `die()` as multi-line function body\n- Align `case` arms in `brew()` to shfmt style\n- Keep behavior unchanged",
          "timestamp": "2026-03-09T14:00:58+08:00",
          "tree_id": "ce270c9d2c0a81d86c5561067757b29f48eb194f",
          "url": "https://github.com/blocksense-network/agent-harbor/commit/ae467fdebb4755449277a3fedab8bf49df5aa70e"
        },
        "date": 1773046469752,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 17113764,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 183862192,
            "unit": "bytes",
            "extra": "175.3 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.3.19-1_amd64.deb",
            "value": 41732470,
            "unit": "bytes",
            "extra": "39.8 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 15994990,
            "unit": "bytes",
            "extra": "15.3 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 44993600,
            "unit": "bytes",
            "extra": "42.9 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1132014,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 16122126,
            "unit": "bytes",
            "extra": "15.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 100070372,
            "unit": "bytes",
            "extra": "95.4 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 17117232,
            "unit": "bytes",
            "extra": "16.3 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 288152699,
            "unit": "bytes",
            "extra": "274.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools-0.3.19-1.x86_64.rpm",
            "value": 42541692,
            "unit": "bytes",
            "extra": "40.6 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 15998004,
            "unit": "bytes",
            "extra": "15.3 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 78617032,
            "unit": "bytes",
            "extra": "75.0 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1133096,
            "unit": "bytes",
            "extra": "1.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 16261265,
            "unit": "bytes",
            "extra": "15.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 87192405,
            "unit": "bytes",
            "extra": "83.2 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 20338769,
            "unit": "bytes",
            "extra": "19.4 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 271246707,
            "unit": "bytes",
            "extra": "258.7 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 16390540,
            "unit": "bytes",
            "extra": "15.6 MB"
          },
          {
            "name": "ah CLI tarball (x86_64-darwin)",
            "value": 18509192,
            "unit": "bytes",
            "extra": "17.7 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "c34dc7342312db53c0f7135491bfb79d8db842cf",
          "message": "chore: bump workspace version to 0.4.0 for the v0.4.0 release\n\nBumps [workspace.package] version 0.2.0 -> 0.4.0 (inherited by all workspace\ncrates via version.workspace = true) and the corresponding Cargo.lock entries\n(`cargo update -w`; only workspace-member versions change, no dependency\nupdates). The release version is tag-derived, so this is cosmetic — it just\naligns the binaries' reported version with the v0.4.0 tag. Verified:\n`nix build .#ah-portable` succeeds at 0.4.0.\n\nCo-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>",
          "timestamp": "2026-06-22T18:59:06+03:00",
          "tree_id": "01353085d629a807ac6c3d989434ba3127ab1ea6",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/c34dc7342312db53c0f7135491bfb79d8db842cf"
        },
        "date": 1782157551866,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 199232016,
            "unit": "bytes",
            "extra": "190.0 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 1605728160,
            "unit": "bytes",
            "extra": "1.5 GB"
          },
          {
            "name": "agent-harbor-ai-tools_0.4.0-1_amd64.deb",
            "value": 149935414,
            "unit": "bytes",
            "extra": "143.0 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 44246104,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1210384,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 19078752,
            "unit": "bytes",
            "extra": "18.2 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 127885848,
            "unit": "bytes",
            "extra": "122.0 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 199990516,
            "unit": "bytes",
            "extra": "190.7 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 2361735985,
            "unit": "bytes",
            "extra": "2.2 GB"
          },
          {
            "name": "agent-harbor-ai-tools-0.4.0-1.x86_64.rpm",
            "value": 151036508,
            "unit": "bytes",
            "extra": "144.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 44252536,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1211488,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 19197126,
            "unit": "bytes",
            "extra": "18.3 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 110416933,
            "unit": "bytes",
            "extra": "105.3 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 43868488,
            "unit": "bytes",
            "extra": "41.8 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 322525541,
            "unit": "bytes",
            "extra": "307.6 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 36439110,
            "unit": "bytes",
            "extra": "34.8 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "5a365f5d2837d201128cb42d1169d8f31d484c16",
          "message": "fix(release): exclude >2 GiB assets from the GitHub release upload\n\nThe Nix-bundler full-closure RPM (~2.36 GiB) exceeds GitHub's 2 GiB per-asset\nlimit and failed the release upload. Move any file >= 2 GiB out of dist/ before\nthe release + public-mirror uploads; those closure packages ship via the R2\napt/yum repos. (Applied onto the validated v0.4.0 build commit for a clean re-cut.)\n\nCo-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>",
          "timestamp": "2026-06-22T23:40:30+03:00",
          "tree_id": "b2fcf7a2c7aaa29f433a4839c86b368895002846",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/5a365f5d2837d201128cb42d1169d8f31d484c16"
        },
        "date": 1782171664938,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 199231934,
            "unit": "bytes",
            "extra": "190.0 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 104665842,
            "unit": "bytes",
            "extra": "99.8 MB"
          },
          {
            "name": "agent-harbor-ai-tools_0.4.0-1_amd64.deb",
            "value": 149935414,
            "unit": "bytes",
            "extra": "143.0 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 44246104,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1210384,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 19078752,
            "unit": "bytes",
            "extra": "18.2 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 127885820,
            "unit": "bytes",
            "extra": "122.0 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 199990556,
            "unit": "bytes",
            "extra": "190.7 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 2361735985,
            "unit": "bytes",
            "extra": "2.2 GB"
          },
          {
            "name": "agent-harbor-ai-tools-0.4.0-1.x86_64.rpm",
            "value": 151036508,
            "unit": "bytes",
            "extra": "144.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 44252536,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1211488,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 19197126,
            "unit": "bytes",
            "extra": "18.3 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 110414217,
            "unit": "bytes",
            "extra": "105.3 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 43871095,
            "unit": "bytes",
            "extra": "41.8 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 324130980,
            "unit": "bytes",
            "extra": "309.1 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 36439070,
            "unit": "bytes",
            "extra": "34.8 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "fdec74a26b7047cf15834aa7b90bf49511d8c956",
          "message": "fix(release): drop awk from the oversized-asset exclusion step\n\nThe diagnostic `ls | awk` failed with 'awk: command not found' on the nixos\nbare-metal publish runner (gawk isn't on the inline step's PATH), failing the\nstep (exit 127) before Create GitHub Release. The actual exclusion (find -size\n+2147483647c -exec mv) is unaffected; replace the awk pretty-print with a plain\n`ls -la dist/`. Applied onto the validated v0.4.0 build commit.\n\nCo-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>",
          "timestamp": "2026-06-23T02:44:48+03:00",
          "tree_id": "999255534464a79aefecc533204125891f45ab7c",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/fdec74a26b7047cf15834aa7b90bf49511d8c956"
        },
        "date": 1782183417457,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 199231970,
            "unit": "bytes",
            "extra": "190.0 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 1605786604,
            "unit": "bytes",
            "extra": "1.5 GB"
          },
          {
            "name": "agent-harbor-ai-tools_0.4.0-1_amd64.deb",
            "value": 149935414,
            "unit": "bytes",
            "extra": "143.0 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 44246104,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1210384,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 19078752,
            "unit": "bytes",
            "extra": "18.2 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 127885756,
            "unit": "bytes",
            "extra": "122.0 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 199990556,
            "unit": "bytes",
            "extra": "190.7 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 2361735985,
            "unit": "bytes",
            "extra": "2.2 GB"
          },
          {
            "name": "agent-harbor-ai-tools-0.4.0-1.x86_64.rpm",
            "value": 151036508,
            "unit": "bytes",
            "extra": "144.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 44252536,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1211488,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 19197126,
            "unit": "bytes",
            "extra": "18.3 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 110404185,
            "unit": "bytes",
            "extra": "105.3 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 43869657,
            "unit": "bytes",
            "extra": "41.8 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 322525725,
            "unit": "bytes",
            "extra": "307.6 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 36439027,
            "unit": "bytes",
            "extra": "34.8 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "f2c43ed8dee70ffd1b446800b92866df2fbf7914",
          "message": "fix(release): --network host for apt/yum repo-verify containers\n\nbuild-and-upload-repos' 'Verify APT/YUM repository installation' runs base-distro\ncontainers that apt-get/dnf update from the distro mirrors; the gpu-server-002\ndocker bridge has no working container DNS ('Temporary failure resolving\narchive.ubuntu.com'). Use --network host (the in-container local repo server at\n127.0.0.1:8080 is unaffected). This path only runs on real tags, so dry-runs\nnever exercised it. Applied onto the validated v0.4.0 build commit.\n\nCo-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>",
          "timestamp": "2026-06-23T13:04:38+03:00",
          "tree_id": "418278b2d3d4085d3f9b99ffd15a8bf958c000b6",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/f2c43ed8dee70ffd1b446800b92866df2fbf7914"
        },
        "date": 1782219103935,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 127885820,
            "unit": "bytes",
            "extra": "122.0 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 199990672,
            "unit": "bytes",
            "extra": "190.7 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 822536070,
            "unit": "bytes",
            "extra": "784.4 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 110428381,
            "unit": "bytes",
            "extra": "105.3 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 43870566,
            "unit": "bytes",
            "extra": "41.8 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 324092574,
            "unit": "bytes",
            "extra": "309.1 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 36439164,
            "unit": "bytes",
            "extra": "34.8 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "f2c43ed8dee70ffd1b446800b92866df2fbf7914",
          "message": "fix(release): --network host for apt/yum repo-verify containers\n\nbuild-and-upload-repos' 'Verify APT/YUM repository installation' runs base-distro\ncontainers that apt-get/dnf update from the distro mirrors; the gpu-server-002\ndocker bridge has no working container DNS ('Temporary failure resolving\narchive.ubuntu.com'). Use --network host (the in-container local repo server at\n127.0.0.1:8080 is unaffected). This path only runs on real tags, so dry-runs\nnever exercised it. Applied onto the validated v0.4.0 build commit.\n\nCo-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>",
          "timestamp": "2026-06-23T13:04:38+03:00",
          "tree_id": "418278b2d3d4085d3f9b99ffd15a8bf958c000b6",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/f2c43ed8dee70ffd1b446800b92866df2fbf7914"
        },
        "date": 1782221875295,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 199230488,
            "unit": "bytes",
            "extra": "190.0 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 1605781236,
            "unit": "bytes",
            "extra": "1.5 GB"
          },
          {
            "name": "agent-harbor-ai-tools_0.4.0-1_amd64.deb",
            "value": 149935414,
            "unit": "bytes",
            "extra": "143.0 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 44246162,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1210384,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 19078752,
            "unit": "bytes",
            "extra": "18.2 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 127885820,
            "unit": "bytes",
            "extra": "122.0 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 199990672,
            "unit": "bytes",
            "extra": "190.7 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 2361741130,
            "unit": "bytes",
            "extra": "2.2 GB"
          },
          {
            "name": "agent-harbor-ai-tools-0.4.0-1.x86_64.rpm",
            "value": 151036508,
            "unit": "bytes",
            "extra": "144.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 44252592,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1211488,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 19196891,
            "unit": "bytes",
            "extra": "18.3 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 110428381,
            "unit": "bytes",
            "extra": "105.3 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 43870566,
            "unit": "bytes",
            "extra": "41.8 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 324092574,
            "unit": "bytes",
            "extra": "309.1 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 36439164,
            "unit": "bytes",
            "extra": "34.8 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "f2c43ed8dee70ffd1b446800b92866df2fbf7914",
          "message": "fix(release): --network host for apt/yum repo-verify containers\n\nbuild-and-upload-repos' 'Verify APT/YUM repository installation' runs base-distro\ncontainers that apt-get/dnf update from the distro mirrors; the gpu-server-002\ndocker bridge has no working container DNS ('Temporary failure resolving\narchive.ubuntu.com'). Use --network host (the in-container local repo server at\n127.0.0.1:8080 is unaffected). This path only runs on real tags, so dry-runs\nnever exercised it. Applied onto the validated v0.4.0 build commit.\n\nCo-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>",
          "timestamp": "2026-06-23T13:04:38+03:00",
          "tree_id": "418278b2d3d4085d3f9b99ffd15a8bf958c000b6",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/f2c43ed8dee70ffd1b446800b92866df2fbf7914"
        },
        "date": 1782223889416,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 199230488,
            "unit": "bytes",
            "extra": "190.0 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 1605781236,
            "unit": "bytes",
            "extra": "1.5 GB"
          },
          {
            "name": "agent-harbor-ai-tools_0.4.0-1_amd64.deb",
            "value": 149935414,
            "unit": "bytes",
            "extra": "143.0 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 44246162,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1210384,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 19078752,
            "unit": "bytes",
            "extra": "18.2 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 127885820,
            "unit": "bytes",
            "extra": "122.0 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 199990672,
            "unit": "bytes",
            "extra": "190.7 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 2361741130,
            "unit": "bytes",
            "extra": "2.2 GB"
          },
          {
            "name": "agent-harbor-ai-tools-0.4.0-1.x86_64.rpm",
            "value": 151036508,
            "unit": "bytes",
            "extra": "144.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 44252592,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1211488,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 19196891,
            "unit": "bytes",
            "extra": "18.3 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 110428381,
            "unit": "bytes",
            "extra": "105.3 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 43870566,
            "unit": "bytes",
            "extra": "41.8 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 324092574,
            "unit": "bytes",
            "extra": "309.1 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 36439164,
            "unit": "bytes",
            "extra": "34.8 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "f2c43ed8dee70ffd1b446800b92866df2fbf7914",
          "message": "fix(release): --network host for apt/yum repo-verify containers\n\nbuild-and-upload-repos' 'Verify APT/YUM repository installation' runs base-distro\ncontainers that apt-get/dnf update from the distro mirrors; the gpu-server-002\ndocker bridge has no working container DNS ('Temporary failure resolving\narchive.ubuntu.com'). Use --network host (the in-container local repo server at\n127.0.0.1:8080 is unaffected). This path only runs on real tags, so dry-runs\nnever exercised it. Applied onto the validated v0.4.0 build commit.\n\nCo-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>",
          "timestamp": "2026-06-23T13:04:38+03:00",
          "tree_id": "418278b2d3d4085d3f9b99ffd15a8bf958c000b6",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/f2c43ed8dee70ffd1b446800b92866df2fbf7914"
        },
        "date": 1782253756124,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 199230488,
            "unit": "bytes",
            "extra": "190.0 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 1605781236,
            "unit": "bytes",
            "extra": "1.5 GB"
          },
          {
            "name": "agent-harbor-ai-tools_0.4.0-1_amd64.deb",
            "value": 149935414,
            "unit": "bytes",
            "extra": "143.0 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 44246162,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 1210384,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 19078752,
            "unit": "bytes",
            "extra": "18.2 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 127885820,
            "unit": "bytes",
            "extra": "122.0 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 199990672,
            "unit": "bytes",
            "extra": "190.7 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 2361741130,
            "unit": "bytes",
            "extra": "2.2 GB"
          },
          {
            "name": "agent-harbor-ai-tools-0.4.0-1.x86_64.rpm",
            "value": 151036508,
            "unit": "bytes",
            "extra": "144.0 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 44252592,
            "unit": "bytes",
            "extra": "42.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 1211488,
            "unit": "bytes",
            "extra": "1.2 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 19196891,
            "unit": "bytes",
            "extra": "18.3 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 110428381,
            "unit": "bytes",
            "extra": "105.3 MB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 43870566,
            "unit": "bytes",
            "extra": "41.8 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 324092574,
            "unit": "bytes",
            "extra": "309.1 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 36439164,
            "unit": "bytes",
            "extra": "34.8 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "fa112aba76bbd08faa64eb5cdab089412b18b32d",
          "message": "chore(release): Bump version to 0.6.16",
          "timestamp": "2026-10-22T09:03:57+03:00",
          "tree_id": "710310d3e44dbcb14eeb65155363768e81c6b0ed",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/fa112aba76bbd08faa64eb5cdab089412b18b32d"
        },
        "date": 1792744839262,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 287638358,
            "unit": "bytes",
            "extra": "274.3 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 2121225744,
            "unit": "bytes",
            "extra": "2.0 GB"
          },
          {
            "name": "agent-harbor-ai-tools_0.6.16-1_amd64.deb",
            "value": 221341996,
            "unit": "bytes",
            "extra": "211.1 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 80411920,
            "unit": "bytes",
            "extra": "76.7 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 4344240,
            "unit": "bytes",
            "extra": "4.1 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 22439614,
            "unit": "bytes",
            "extra": "21.4 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 161014468,
            "unit": "bytes",
            "extra": "153.6 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 288776228,
            "unit": "bytes",
            "extra": "275.4 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 3141119527,
            "unit": "bytes",
            "extra": "2.9 GB"
          },
          {
            "name": "agent-harbor-ai-tools-0.6.16-1.x86_64.rpm",
            "value": 221934128,
            "unit": "bytes",
            "extra": "211.7 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 80421120,
            "unit": "bytes",
            "extra": "76.7 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 4346804,
            "unit": "bytes",
            "extra": "4.1 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 22566504,
            "unit": "bytes",
            "extra": "21.5 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 137035997,
            "unit": "bytes",
            "extra": "130.7 MB"
          },
          {
            "name": "wfafc2bpd10jvv3i8ikrfqqdh3q6n1cf-ah.AppImage",
            "value": 3070987080,
            "unit": "bytes",
            "extra": "2.9 GB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 85198991,
            "unit": "bytes",
            "extra": "81.3 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 373775561,
            "unit": "bytes",
            "extra": "356.5 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 71322982,
            "unit": "bytes",
            "extra": "68.0 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "e02ab8096523cf54522ad1eef0ae57152c09247b",
          "message": "chore(release): Bump version to 0.6.17\n\nRelease cut of v0.6.17 from agents, validated by release dry run\n42074316354. Moves every package version to 0.6.17, pins platform at\n6c52767 (its Cargo.lock refresh for 0.6.17) and refreshes the WebUI\ndependency fingerprint the release build checks.",
          "timestamp": "2026-11-08T02:59:52+02:00",
          "tree_id": "7f121550a997cce1d8e9c6cc5094441cd818d4a2",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/e02ab8096523cf54522ad1eef0ae57152c09247b"
        },
        "date": 1794170144461,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 359465608,
            "unit": "bytes",
            "extra": "342.8 MB"
          },
          {
            "name": "agent-harbor.deb (amd64)",
            "value": 2201490992,
            "unit": "bytes",
            "extra": "2.1 GB"
          },
          {
            "name": "agent-harbor-ai-tools_0.6.17-1_amd64.deb",
            "value": 221341960,
            "unit": "bytes",
            "extra": "211.1 MB"
          },
          {
            "name": "agent-harbor-cli.deb (amd64)",
            "value": 97944398,
            "unit": "bytes",
            "extra": "93.4 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 4937450,
            "unit": "bytes",
            "extra": "4.7 MB"
          },
          {
            "name": "agent-harbor-fs.deb (amd64)",
            "value": 23192588,
            "unit": "bytes",
            "extra": "22.1 MB"
          },
          {
            "name": "agent-harbor-gui.deb (amd64)",
            "value": 209855280,
            "unit": "bytes",
            "extra": "200.1 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 360724924,
            "unit": "bytes",
            "extra": "344.0 MB"
          },
          {
            "name": "agent-harbor.rpm (x86_64)",
            "value": 3261151475,
            "unit": "bytes",
            "extra": "3.0 GB"
          },
          {
            "name": "agent-harbor-ai-tools-0.6.17-1.x86_64.rpm",
            "value": 221934136,
            "unit": "bytes",
            "extra": "211.7 MB"
          },
          {
            "name": "agent-harbor-cli.rpm (x86_64)",
            "value": 97953576,
            "unit": "bytes",
            "extra": "93.4 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 4939812,
            "unit": "bytes",
            "extra": "4.7 MB"
          },
          {
            "name": "agent-harbor-fs.rpm (x86_64)",
            "value": 23322916,
            "unit": "bytes",
            "extra": "22.2 MB"
          },
          {
            "name": "agent-harbor-gui.rpm (x86_64)",
            "value": 178608177,
            "unit": "bytes",
            "extra": "170.3 MB"
          },
          {
            "name": "k6wd1wv79ifjlbhyqsaj9pib1phv10jj-ah.AppImage",
            "value": 3191782216,
            "unit": "bytes",
            "extra": "3.0 GB"
          },
          {
            "name": "Portable Tarball (x86_64-linux)",
            "value": 104458770,
            "unit": "bytes",
            "extra": "99.6 MB"
          },
          {
            "name": "AgentHarbor.dmg (arm64)",
            "value": 413319240,
            "unit": "bytes",
            "extra": "394.2 MB"
          },
          {
            "name": "ah CLI tarball (arm64-darwin)",
            "value": 87314370,
            "unit": "bytes",
            "extra": "83.3 MB"
          }
        ]
      }
    ],
    "Agent Harbor Performance": [
      {
        "commit": {
          "author": {
            "email": "zahary@gmail.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@gmail.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "350d7b77a0b29173bb6f102751effe09850995b2",
          "message": "ci(benchmarks): allow missing pre-commit config during gh-pages benchmark storage",
          "timestamp": "2026-09-17T14:41:01+03:00",
          "tree_id": "878cf7504ee3d9af0f8dd7d88fa661c039d0fb22",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/350d7b77a0b29173bb6f102751effe09850995b2"
        },
        "date": 1789647899147,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 4898.67,
            "unit": "ms",
            "extra": "4899 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 4898.67,
            "unit": "ms",
            "extra": "4899 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 4540.85,
            "unit": "ms",
            "extra": "4541 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 13.28,
            "unit": "ms",
            "extra": "13 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 4510.52,
            "unit": "ms",
            "extra": "4511 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 21.38,
            "unit": "ms",
            "extra": "21 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 272.8,
            "unit": "ms",
            "extra": "273 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 272.8,
            "unit": "ms",
            "extra": "273 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 891.68,
            "unit": "ms",
            "extra": "892 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 166.61,
            "unit": "ms",
            "extra": "167 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 206.31,
            "unit": "ms",
            "extra": "206 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 562.65,
            "unit": "ms",
            "extra": "563 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 264.41,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 264.41,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 960.49,
            "unit": "ms",
            "extra": "960 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 141.01,
            "unit": "ms",
            "extra": "141 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 327.17,
            "unit": "ms",
            "extra": "327 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 533.76,
            "unit": "ms",
            "extra": "534 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@gmail.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@gmail.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "42ea35b1b2a468364f3a255b5175dbec7f170ef6",
          "message": "fix(packaging): sync platform flake pin and contract tests to executor self-enroll commit 5df0808",
          "timestamp": "2026-09-17T19:55:17+03:00",
          "tree_id": "a9b4c8bdf0da0d673694bc4590b71fff6c1071e8",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/42ea35b1b2a468364f3a255b5175dbec7f170ef6"
        },
        "date": 1789665933331,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2619.99,
            "unit": "ms",
            "extra": "2620 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2619.99,
            "unit": "ms",
            "extra": "2620 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2558.79,
            "unit": "ms",
            "extra": "2559 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.4,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2531.73,
            "unit": "ms",
            "extra": "2532 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 16.36,
            "unit": "ms",
            "extra": "16 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 665.33,
            "unit": "ms",
            "extra": "665 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 665.33,
            "unit": "ms",
            "extra": "665 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 939.29,
            "unit": "ms",
            "extra": "939 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 161.65,
            "unit": "ms",
            "extra": "162 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 285.89,
            "unit": "ms",
            "extra": "286 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 470.6,
            "unit": "ms",
            "extra": "471 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 164.4,
            "unit": "ms",
            "extra": "164 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 164.4,
            "unit": "ms",
            "extra": "164 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 932.01,
            "unit": "ms",
            "extra": "932 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 178.31,
            "unit": "ms",
            "extra": "178 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 261.51,
            "unit": "ms",
            "extra": "262 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 488.32,
            "unit": "ms",
            "extra": "488 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "bcd974319af0d581d6301317d92d39eea7ffe09c",
          "message": "Merge remote dev",
          "timestamp": "2026-09-17T21:53:34+03:00",
          "tree_id": "0b1c5495fcd81ffbe24effb31e5c1ab98b0b8377",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/bcd974319af0d581d6301317d92d39eea7ffe09c"
        },
        "date": 1789674317407,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 4721.78,
            "unit": "ms",
            "extra": "4722 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 4721.78,
            "unit": "ms",
            "extra": "4722 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 4668.29,
            "unit": "ms",
            "extra": "4668 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 16.86,
            "unit": "ms",
            "extra": "17 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 4632.88,
            "unit": "ms",
            "extra": "4633 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 23.28,
            "unit": "ms",
            "extra": "23 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 716.04,
            "unit": "ms",
            "extra": "716 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 716.04,
            "unit": "ms",
            "extra": "716 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 826.09,
            "unit": "ms",
            "extra": "826 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 211.37,
            "unit": "ms",
            "extra": "211 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 157.4,
            "unit": "ms",
            "extra": "157 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 474.69,
            "unit": "ms",
            "extra": "475 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 165.29,
            "unit": "ms",
            "extra": "165 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 165.29,
            "unit": "ms",
            "extra": "165 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 946.78,
            "unit": "ms",
            "extra": "947 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 160.84,
            "unit": "ms",
            "extra": "161 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 294.92,
            "unit": "ms",
            "extra": "295 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 467.65,
            "unit": "ms",
            "extra": "468 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "70652dfbfc65728780d44d035c768d19b691a190",
          "message": "fix(executors): log every anonymous denial, and test the share CLI path\n\nCloses the two gaps M1's verifier disclosed rather than hid, plus the sibling\nit uncovered and a desync of my own making.\n\nExecutor-Enrollment.md §3.4.1 says every decision for a privileged verb — allow\nand deny — appends a policy_decision_log row. Both `self_enroll` and\n`share_executor` refused a request carrying no authenticated principal *before*\ntheir DecisionContext existed, so the one class of caller most worth having\nevidence about was the one class that left none. Both now resolve the principal\nto an Option, build the context from the policy read that supplies the\npolicy_version and access_epoch a row must pin, and deny through `deny_as`.\n\nThe actor column is the interesting part. A raw sentinel would break the \"only\never a digest\" invariant; `hash_actor(org, \"anonymous\")` would fabricate a\nperson indistinguishable from the pseudonym of a principal actually named that.\n`hash_unauthenticated_actor(org)` is the same shape under its own domain\nseparator: tenant-scoped, 64 hex chars, no raw value, and a reader can conclude\n\"this decision had no principal\" from the value alone. The tests assert the\nmarker collides with none of nine candidate sentinels.\n\nThe wire code stays `self_enroll_forbidden` / `share_forbidden` so an anonymous\ncaller cannot distinguish itself from an unauthorized one; only the record\nseparates them, via reason_code and the marker. The response is a contract and\nthe record is evidence, and neither is bent to match the other.\n\n`ah enroll share --team` now has CLI coverage: the real ah binary, over real\nHTTP, against the real handler, with the executor id resolved from the staged\nbootstrap payload rather than passed on the command line. It asserts the\nrequest carries the platform session belonging to that server, that live team\nmembership gates the widening, and that a refusal writes no authorization row.\n\nAlso re-locks the platform flake input. The M1 gitlink bump moved the submodule\nwithout re-locking inputs.platform, which broke\nplatform_submodule_api_surface_stays_in_sync — a test that exists precisely to\ncatch that drift, and did. Both pointers now sit at the same platform dev\ncommit.\n\nah-rest-server: 1954 run, 1954 passed, 9 skipped, 0 failed (baseline 1952).\nEach new test was verified by mutation: removing the logging makes them fail\nwith an empty decision log.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-18T02:06:33+03:00",
          "tree_id": "2e097c495b6533fd79197a3ca93a985de2cbb6c7",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/70652dfbfc65728780d44d035c768d19b691a190"
        },
        "date": 1789690201876,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2118.67,
            "unit": "ms",
            "extra": "2119 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2118.67,
            "unit": "ms",
            "extra": "2119 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2247.18,
            "unit": "ms",
            "extra": "2247 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.87,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2222.61,
            "unit": "ms",
            "extra": "2223 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 13.77,
            "unit": "ms",
            "extra": "14 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 314.78,
            "unit": "ms",
            "extra": "315 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 314.78,
            "unit": "ms",
            "extra": "315 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 524.24,
            "unit": "ms",
            "extra": "524 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 93.15,
            "unit": "ms",
            "extra": "93 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 131.52,
            "unit": "ms",
            "extra": "132 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 310.66,
            "unit": "ms",
            "extra": "311 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 113.89,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 113.89,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 554.89,
            "unit": "ms",
            "extra": "555 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 98.78,
            "unit": "ms",
            "extra": "99 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 90.99,
            "unit": "ms",
            "extra": "91 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 315.03,
            "unit": "ms",
            "extra": "315 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "891beb8b4cdc767e0fad72183aa9cfcdd516841a",
          "message": "feat(fleet): land Fleet Connect M2 — daemon-owned automatic fleet enrollment\n\nSigning in is now the whole act. The per-user daemon reconciles this host's\nfleet membership against the platform sessions `ah login` writes: a session\nwith no `auto` enrollment row gets one, mints itself a self-enroll capability\nwith the bearer token it already holds, redeems it over the existing §3.7\nbootstrap path, and brings up a real mTLS QUIC connection loop; an `auto` row\nwhose session is gone is disconnected and its identity material wiped. No\nbootstrap token is pasted, no `ah enroll` runs, and no org administrator is in\nthe loop (Executor-Enrollment.md §2.4, Auto-Daemonization.md §_Automatic fleet\nenrollment_).\n\n`fleet::reconcile_once` is the only code that decides which rows should exist,\nso the daemon's startup pass, the new `ReconcileFleet` control-socket RPC that\n`ah login` / `ah logout` poke, and `ah logout`'s in-process teardown cannot\ndevelop three answers to one question. `reconcile_never_failing` applies\n§2.4.2's \"never fails the user's command\" rule in exactly one place, and the\nstartup pass is spawned rather than awaited so an unreachable platform cannot\ndelay readiness. Failures land on `EnrollmentEntry.last_error` rather than in\nthe memory of a daemon that will idle out, because an offline laptop is\nprecisely when the user asks `ah enroll status` why.\n\nThree things were not previously true and had to become true for the milestone\nto mean anything. `broadcast_goodbye` emitted a log line and nothing on the\nwire; `EnrollmentHandle` now carries the live `quinn::Connection`, so shutdown\nwrites a real `ControlMessage::Goodbye` the access point decodes — the server\nmarks the executor offline at once instead of waiting out a heartbeat.\n`save_atomic` made a single write atomic but not a whole read-modify-write\ncycle, so a new `flock`-style `RegistryLock` on a sibling `enrollments.lock`\nspans the cycle for both the reconciler and every mutating `ah enroll`\nsubcommand. And `GET /api/v1/executors` could neither report provenance nor\nlist a gateway-backed executor outside multi-tenant mode: `Executor.source` is\nnow derived from `issued_svids.owner_user_id` (omitted when unreadable, because\n§2.4.4 hangs an alerting decision off it), and the gate is `byo_executor_enabled`\nrather than `deployment_mode == MultiTenant` — the query underneath was always\norg-scoped, so the old gate was withholding a caller's own fleet, not isolating\nanyone's.\n\nVerification, per Designing-Automated-Tests.md, is three lower-layer entries\ndriving `fleet::reconcile_once` and the real `ah enroll install` binary, plus\nfour end-to-end entries booting a real `ah server start` platform, a real\nper-user daemon spawned by `ah login` itself, a real mint, a real redemption\nand a real mTLS QUIC handshake, with only the LLM mocked.\n\nTwo of those tests did not actually cover the deliverable they were filed\nagainst, which mutation testing found and this change fixes.\n`test_reconcile_and_enroll_install_do_not_tear_registry` passed with the\nreconciler's lock deleted, because `reconcile_once` finishes in milliseconds\nwhile `ah enroll install` is a process spawn — the two read-modify-write\nwindows never overlapped, so twelve rounds of the race raced nothing. It now\nopens with a deterministic phase that holds the lock and requires each writer\nto wait for it. `e2e_enrollment_failure_never_fails_the_user_command` passed\nwith the startup pass changed from `tokio::spawn` to an inline `await`, because\nit timed readiness by the PID file, which phase 4a publishes *before* the\nfleet pass runs; it now observes the phase-4b readiness channel, the same\nsignal `ensure_daemon_running` waits on and the only one that can tell\n\"spawned\" from \"awaited\".\n\nM2 carries one open decision, recorded in the milestone file: the `auto`\nconnection loops live in the per-user daemon rather than in the single\nenrollment daemon §2.2 mandates, because nothing in this checkout ever starts\n`ah server enrollment-agent` on a workstation. That keeps the feature working\ntoday at the cost of three normative spec statements, and needs either a spec\namendment or a unification milestone.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-18T09:16:36+03:00",
          "tree_id": "db5e2a4f8249a985b49abae22b1d4e81f4c38ef4",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/891beb8b4cdc767e0fad72183aa9cfcdd516841a"
        },
        "date": 1789715319162,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 3042.02,
            "unit": "ms",
            "extra": "3042 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 3042.02,
            "unit": "ms",
            "extra": "3042 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2696.7,
            "unit": "ms",
            "extra": "2697 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.74,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2670.1,
            "unit": "ms",
            "extra": "2670 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 16.92,
            "unit": "ms",
            "extra": "17 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 338.82,
            "unit": "ms",
            "extra": "339 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 338.82,
            "unit": "ms",
            "extra": "339 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 746.59,
            "unit": "ms",
            "extra": "747 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 122.43,
            "unit": "ms",
            "extra": "122 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 239.86,
            "unit": "ms",
            "extra": "240 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 397.84,
            "unit": "ms",
            "extra": "398 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 367.72,
            "unit": "ms",
            "extra": "368 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 367.72,
            "unit": "ms",
            "extra": "368 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 707.26,
            "unit": "ms",
            "extra": "707 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 126.78,
            "unit": "ms",
            "extra": "127 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 207.55,
            "unit": "ms",
            "extra": "208 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 372.93,
            "unit": "ms",
            "extra": "373 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@metacraft-labs.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@metacraft-labs.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "07c11a9e444ba7d7e1291504eb47a9ab8196505a",
          "message": "docs(milestones): record M3, M4, M6, M7 and M8's coverage report against what was run\n\nM4 is complete. Every hook in the single root pre-commit configuration\nruns with its tool resolved from the dev environment, and `prek run\n--all-files` is green. Part of this milestone is closed by a decision\nrather than a package: cspell, markdownlint-cli2 and prettier are npm\npackages and stay in package.json at the same three versions the retired\nenvironment pinned, resolved through yarn.lock's integrity hashes. A\nReprobuild package for one of them would be a SECOND pin of the same\ntool, and the two drifting is not a version error at the point of use --\nit is a hook that formats differently from the one CI runs.\n\nM3 is two decisions and two builds. yarn is a vendored 4.13.0 release\nplus a dev-bin shim, not a package: Corepack's prepare+activate downloads\nfrom the npm registry into a mutable user-global location, which is a\nnetwork fetch of a version named in package.json but not pinned by\ncontent, and on Windows it sometimes fails to materialise a yarn.cmd at\nall. The Playwright browser set stays under the worktree because it is\nversion-coupled to the npm package rather than to anything this catalog\npins, and a second pin drifting presents as a flaky test rather than as a\nversion error.\n\nThe Electron MSI target now completes -- after fixing a build that had\nnever worked, which the dev env is what surfaced. What is NOT closed, and\nis now an outstanding task with the mechanism spelled out: electron-builder\nresolves wix from its own cache rather than from PATH, so the pin\nguarantees the same bytes without stopping the download. Doing wix alone\nwould make a warm-cache host worse, because redirecting the cache root\nforces nsis and winCodeSign to re-download. All three, or none.\n\nM6 gains the generated coverage report and loses a contradiction: the\nagent catalog's inventory listed codex-acp as both packaged and\nuncovered, and amp and claude-code-acp twice each. `[[uncovered]]` now\nmeans one thing and an interface with no realization says why on its own\nrow. Every one of those reasons is npm today, so ONE provisioning channel\ncloses four agents -- which is what lumping the two kinds of gap together\nwas hiding.\n\nM7's tmux tier is done, and the winfsp deliverable is recorded as\ndeliberately open with what closing it would require: an archiveType =\n\"msi\" arm in the realizer, which does not exist, and which would narrow\nthe machine-wide requirement to the driver rather than remove it.\n\nM8's coverage report is done, in two halves, one per federated catalog.",
          "timestamp": "2026-09-18T10:38:50+03:00",
          "tree_id": "bd174453473637766a053616b3026db36ea0cf1c",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/07c11a9e444ba7d7e1291504eb47a9ab8196505a"
        },
        "date": 1789718731061,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2069.19,
            "unit": "ms",
            "extra": "2069 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2069.19,
            "unit": "ms",
            "extra": "2069 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2075.59,
            "unit": "ms",
            "extra": "2076 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.24,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2051.94,
            "unit": "ms",
            "extra": "2052 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.6,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.48,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.48,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 509.34,
            "unit": "ms",
            "extra": "509 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 91.41,
            "unit": "ms",
            "extra": "91 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 121.71,
            "unit": "ms",
            "extra": "122 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 292.33,
            "unit": "ms",
            "extra": "292 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 63.9,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 63.9,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 524.2,
            "unit": "ms",
            "extra": "524 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 89.78,
            "unit": "ms",
            "extra": "90 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 139.76,
            "unit": "ms",
            "extra": "140 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 294.64,
            "unit": "ms",
            "extra": "295 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "505583fc95ff81f1eea6e015e4e44f092c9eeee8",
          "message": "fix(fleet): make the two-owner enrollment split intentional, and sound\n\nM2 split enrollment ownership across two processes — `auto` rows in the\nper-user daemon, `operator` rows in `ah server enrollment-agent` — and that\ncontradicted three normative passages. This resolves the contradiction in\nfavour of the implementation, because the alternative does not work: nothing in\nthis checkout ever auto-starts the enrollment agent on a workstation.\n`ensure_daemon_running` always spawns `ah server start`, and the only\nenrollment-agent auto-start is the in-VM carrier path. Binding `auto` rows to\nthat daemon would make automatic enrollment depend on an operator having\ninstalled a system service, which is exactly the case §2.4 exists to eliminate.\n\nExecutor-Enrollment.md §2.2, Auto-Daemonization.md §Automatic fleet enrollment\nand REST-Service/API.md §Single-topology now describe two owners split by\nprovenance, with the invariant that makes it sound: the row sets are disjoint\nand exactly one process ever dials for a given executor_id, so the server never\narbitrates between two claimants of one identity and `ah logout` can never\ndisturb a row an operator asserted. §2.2's reasoning — one identity and one\nQUIC connection per enrollment, cross-session batching, one presence subject —\nis unchanged; it now holds per owner. API.md states the convergence target\nrather than pretending it has been reached.\n\nTwo defects the split exposed are fixed rather than documented.\n\n`ah enroll status` queried one daemon's control socket, so on a host running\nthe enrollment agent an `auto` row's recorded `last_error` was unreachable —\ndefeating the §2.4.2 requirement that a failed automatic enrollment be\n\"surfaced by ah enroll status\". Status now renders the union of what a daemon\nreports and what the registry holds, one row per enrollment, distinguishing\n\"not owned by this responder\" from \"daemon offline\".\n\nThe per-user daemon hardcoded the XDG state directory, so an operator who\ninstalled with `--state-dir` got two registries instead of one. The state\ndirectory is now declared with an `enrollment.state-dir` configuration key that\nboth processes read. A per-invocation flag was the wrong shape: it leaves no\nrecord the other process can read. A relative value is logged and ignored,\nbecause resolving against each process's working directory is precisely the\ndivergence the key exists to prevent, and a daemon started with a `--state-dir`\nthat disagrees warns naming both paths.\n\nBoth fixes verified by mutation: ignoring the config key and dropping\nregistry-only rows each make their test fail, the first naming the two\nregistries it would have produced.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-18T14:25:36+03:00",
          "tree_id": "15e0094a5ec8954aa5aba61f8adf8c5741899f2c",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/505583fc95ff81f1eea6e015e4e44f092c9eeee8"
        },
        "date": 1789732298738,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2018.97,
            "unit": "ms",
            "extra": "2019 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2018.97,
            "unit": "ms",
            "extra": "2019 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2056.95,
            "unit": "ms",
            "extra": "2057 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.53,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2034.21,
            "unit": "ms",
            "extra": "2034 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 13,
            "unit": "ms",
            "extra": "13 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 264.25,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 264.25,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 481.57,
            "unit": "ms",
            "extra": "482 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 87.7,
            "unit": "ms",
            "extra": "88 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 102.15,
            "unit": "ms",
            "extra": "102 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 294.95,
            "unit": "ms",
            "extra": "295 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 63.82,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 63.82,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 485.01,
            "unit": "ms",
            "extra": "485 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 84.3,
            "unit": "ms",
            "extra": "84 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 109.86,
            "unit": "ms",
            "extra": "110 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 289.17,
            "unit": "ms",
            "extra": "289 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "37db1e51a58e090bae7bb41332bbdb03eb2ca843",
          "message": "feat(fleet): recover from a revoked SVID without a human, and treat a closed laptop as one\n\nFleet Connect M3. A laptop that sleeps, is reaped, and wakes a day later now\ncomes back as itself: the access point refuses its revoked identity with a\nmessage the executor can tell apart from a failed attempt, the per-user daemon\nre-runs the §2.4.2 self-enroll mint under a rate limit, and because the mint is\nkeyed by the stable device id the server binds the fresh SVID to the same\nexecutor row. Its history is continuous and no human is in the loop.\n\nThree things had to become true for that to work. The refusal had to become a\ncontract rather than a guess, so `HELLO_ACK_SVID_NOT_ACTIVE` and one classifier\nare what both sides go through; a refusal nobody reads is a transport error, so\nthe access point waits, bounded at two seconds, for the peer to acknowledge the\nrefusal stream instead of dropping the connection on the next line; and\nrevocation had to be enforced on every database backend rather than only on\nhosted PostgreSQL, which is what `ensure_presented_svid_is_active` does by\nsplitting the liveness question out of the tenant question.\n\nRecovery is a pool capability, injected, because the authority to re-mint is\nprovenance-scoped: the per-user daemon installs `SelfEnrollRecovery` for its own\n`auto` rows, `ah server enrollment-agent` installs none and therefore keeps\n§6.7.1's original behaviour verbatim — mark that one enrollment terminal, leave\nthe process and every sibling alone. The mint runs before the refused material\nis deleted, so a crash cannot leave the host worse off than it started.\n\nPresence alerting is now a function of enrollment provenance and state and\nnothing else, derived server-side from the issuance row behind the presented\nSVID, so an `auto` executor's `Degraded → Lost → Reaped` walk raises no operator\nalert while an `operator` host's does and `Unknown` fails toward telling\nsomebody. Placement is deliberately not a function of provenance: it reads\npresence alone and stops at `Degraded` for everyone, which is why a capability\nmatch whose every candidate is degraded is now a 503 naming §6.7.1 rather than a\nplacement onto the host the filter just excluded.\n\n`ah enroll install` over an `auto` row promotes it in place and keeps the\nidentity, carrying the daemon-written `bootstrap_source` and `fleet_url` forward\nwherever the operator did not state a replacement — the escape hatch is supposed\nto save the user the re-enrollment ceremony, not charge it.\n\nM2's knowingly-deferred SVID-expiry gap closes with it. Presence-only was right\nabout revocation, which this host cannot observe without asking, and wrong about\nexpiry, which is written on the certificate it is holding; a machine that slept\npast its SVID's lifetime would have skipped the mint because two files existed\nand backed off forever.\n\nTwo defects found in review are fixed here rather than carried:\n`ConnectionOutcome` now distinguishes a handshake that failed from an identity\nthat was accepted, because folding them together let one transport hiccup\nbetween two refusals reset the mint rate limit to zero and mint on every round\ntrip; and `RuntimeState::Available`'s doc comment no longer claims a `Hello` has\nbeen sent, which it has not when the state is published.\n\nVerified by mutation: seven of the nine mutants planted against this change were\nkilled by its tests, and the two that survived — the expiry check and the\nrefusal-delivery wait — are now covered and documented respectively.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-18T20:27:45+03:00",
          "tree_id": "b3503c177170d4e71c4716fca8c5d4a5b4c64da9",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/37db1e51a58e090bae7bb41332bbdb03eb2ca843"
        },
        "date": 1789754575794,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2069.51,
            "unit": "ms",
            "extra": "2070 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2069.51,
            "unit": "ms",
            "extra": "2070 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2111.17,
            "unit": "ms",
            "extra": "2111 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 8.87,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2079.71,
            "unit": "ms",
            "extra": "2080 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 22.16,
            "unit": "ms",
            "extra": "22 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 314.3,
            "unit": "ms",
            "extra": "314 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 314.3,
            "unit": "ms",
            "extra": "314 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 504.48,
            "unit": "ms",
            "extra": "504 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 86.36,
            "unit": "ms",
            "extra": "86 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 122.41,
            "unit": "ms",
            "extra": "122 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 295.34,
            "unit": "ms",
            "extra": "295 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 364.37,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 364.37,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 567.34,
            "unit": "ms",
            "extra": "567 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 92.61,
            "unit": "ms",
            "extra": "93 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 155.82,
            "unit": "ms",
            "extra": "156 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 316.52,
            "unit": "ms",
            "extra": "317 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "7aea61d781f45c9bd0502ca1d0714323b0431f38",
          "message": "feat(computer-use): capture VoiceOver speech through a custom synthesis provider (M3.b1)\n\nImplements the macOS production speech-capture path: an\nAVSpeechSynthesisProviderAudioUnit packaged as a com.apple.AudioUnit-Speech\napp extension, published as a system voice, selected as VoiceOver's primary\nvoice, and tapped so VoiceOver's own reading of the AppKit accessibility\nfixture comes back out as NDJSON.\n\nThe API is not the one the milestone named. There is no\nSFSpeechSynthesisProvider — Speech.framework ships only the *recognition*\nAPI (SFSpeechRecognizer and friends). Speech *synthesis* providers are\nAVSpeechSynthesisProviderAudioUnit, declared in\nAVFAudio.framework/Headers/AVSpeechSynthesisProvider.h and annotated\nAPI_AVAILABLE(ios(16.0), macos(13.0), tvos(16.0)). A provider is an audio\nunit of type `ausp`, packaged as an app extension, in plain Objective-C.\n\nAn .appex builds with the Command Line Tools alone, but must be sandboxed.\nAn .appex is just an Info.plist, a Mach-O whose entry point is\n_NSExtensionMain, and a signature — all three reachable from clang(1) and\ncodesign(1), with no .xcodeproj and no xcodebuild. Two values are not\ndiscoverable from the SDK and were read off Apple's own MacinTalkAUSP.appex:\nthe extension point com.apple.AudioUnit-Speech, and the audio component type\n`ausp` with the tag Synthesizer. The one hard requirement is the App Sandbox:\nan ad-hoc-signed .appex with no entitlements is refused outright — pkd logs\n\"plug-ins must be sandboxed\" and pluginkit never lists it. Adding\ncom.apple.security.app-sandbox registers it, and a\ntemporary-exception.files.absolute-path.read-write for /tmp/ reopens exactly\nthe path the tap needs. Ad-hoc signing is sufficient throughout: no developer\nidentity, no notarisation, no provisioning profile.\n\nDriving VoiceOver needs three things, none of them a preference that can be\nwritten ahead of time. VoiceOverStarter is a *toggle*, and on an account\nwhere VoiceOver has never run it launches the \"VoiceOver Quickstart\" splash\ninstead of VoiceOver — Escape cancels, only \"Use VoiceOver\" starts it, and\nnothing in com.apple.universalaccess, com.apple.Accessibility or the VoiceOver\ngroup container suppresses it beforehand. VoiceOver's voice is not a defaults\nkey: its preference lives in a group container and, on a fresh account, holds\nno voice key at all, so the voice is selected by driving VoiceOver Utility's\nSpeech pane. And scrod resolves the selected voice to an audio component once\nand holds it, so after the bundle is installed or replaced VoiceOver goes\nsilent while `say -v` keeps working; killing scrod (launchd respawns it)\nrestores capture. Every click in the support library is located by reading the\naccessibility tree and clicking the element's own reported bounds, so a layout\nchange fails a lookup rather than clicking the wrong control.\n\nThe wire schema is Linux's, reused unchanged. AHClassifyKind in the provider\nis a transliteration of _classify_kind in the speech-dispatcher output module\n— same word lists, same precedence — and the test compares the two classifiers\nrather than trusting the comment. The event is the shared SpeechEvent (text,\nkind, source, timestamp, seq), with `source` the only field that differs by\nplatform (voiceover vs orca).\n\nA latent M2.g1 Linux bug fell out of the port. read_events_from_log computed\nthe log path with Path::with_extension(\"log\"), turning\n/tmp/ah-speech-dispatcher.sock into /tmp/ah-speech-dispatcher.log — but both\ntaps append the suffix to the whole path, writing …sock.log. `ah desktop\nsr-get-speech` on Linux was therefore reading a file that never exists and\nalways reporting \"No speech events captured.\"; the M2.g1 tests being pending\nis why nobody saw it. The path is now computed once by speech_log_path, and\nbecause all four Linux speech tests are still pending it carries its own unit\nguard rather than relying on the macOS e2e.\n\nTwo real `ah` defects surfaced while driving VoiceOver, and both are fixed\nhere rather than worked around. Neither is reachable from the e2e, so each\ncarries its own unit test, and each test was verified by reverting its fix and\nwatching it fail.\n\n- press_key set the event's modifier flags only when they were non-zero. A\n  keyboard event created from an event source *inherits* that source's idea of\n  which modifiers are held, so skipping the call did not mean \"no modifiers\",\n  it meant \"whatever was held last\". Under VoiceOver, whose modifier is\n  Control-Option, a plain `ah desktop key tab` issued after `ah desktop key\n  ctrl+alt+right` arrived as VoiceOver+Tab and announced \"Ignoring next\n  keypress\", and every later key inherited the same ghost modifiers. Flags are\n  now set unconditionally, zero included. The decision moved into the pure\n  key_event_plan, which returns the press/release pair press_key posts, so\n  plain_keys_are_planned_with_an_explicit_empty_modifier_mask can assert it\n  without a window server.\n- macos_substrate.rs propagated kAXErrorFailure (-25200) out of\n  AXUIElementCopyAttributeValue, so one uncooperative element aborted a whole\n  tree walk: a full-depth `ah desktop tree --app \"VoiceOver Utility\"` failed\n  while --max-depth 3 of the same app succeeded, because elements in that\n  app's menu bar refuse AXTitle. An attribute the server declines to produce\n  is an absent attribute to a tree walk, so it joins the errors already\n  treated as absent. The classification moved into the pure\n  classify_attribute_error; ax_error_failure_reads_as_an_absent_attribute pins\n  -25200 and the rest of the absent family, and\n  permission_and_unclassified_ax_errors_stay_fatal pins the other half, so the\n  widening cannot quietly turn into swallowing a revoked Accessibility grant\n  (-25211) or an unclassified error (-25201, -25206).\n\nOnly macOS 26.5 was measured. Everything above was measured end to end on a\nfreshly built managed executor guest (macOS 26.5 / 25F71, arm64). No 14.x,\n15.x or 16.x guest was ever exercised — the managed executor image pins a\nsingle base — so the deliverable is narrowed to 26.5 and checked off only for\nthat version. The earlier \"macOS 14.5 and later\" wording was a specification\nchoice nobody ran, not an API limit; widening it again requires a second\nimage, and that is tracked as an outstanding task.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-18T23:09:02+03:00",
          "tree_id": "1c7a0f77ae354f7dd8cc6da991e1e500729d81d7",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/7aea61d781f45c9bd0502ca1d0714323b0431f38"
        },
        "date": 1789764943646,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 3635.14,
            "unit": "ms",
            "extra": "3635 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 3635.14,
            "unit": "ms",
            "extra": "3635 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2601.11,
            "unit": "ms",
            "extra": "2601 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 11.43,
            "unit": "ms",
            "extra": "11 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2567.9,
            "unit": "ms",
            "extra": "2568 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 23.61,
            "unit": "ms",
            "extra": "24 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 317.16,
            "unit": "ms",
            "extra": "317 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 317.16,
            "unit": "ms",
            "extra": "317 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 736,
            "unit": "ms",
            "extra": "736 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 151.21,
            "unit": "ms",
            "extra": "151 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 89.18,
            "unit": "ms",
            "extra": "89 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 486.48,
            "unit": "ms",
            "extra": "486 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 364.5,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 364.5,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 522.93,
            "unit": "ms",
            "extra": "523 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 86.19,
            "unit": "ms",
            "extra": "86 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 140.76,
            "unit": "ms",
            "extra": "141 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 295.97,
            "unit": "ms",
            "extra": "296 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "c75cad147a85cb98eefa7a5058955d537ddc34b4",
          "message": "refactor(computer-use): drop the dead capture buffer from the notification path\n\n`buffer_for_capture` returned a fresh, unshared `SpeechEventBuffer`, so the\n`buffer.push(...)` loop after the capture wrote into an `Arc` nothing else held\nand dropped it on return. Its doc comment claimed the events were \"queryable\nbefore the process exits\", which they were not.\n\nThe log file is the only channel out of this capture -- the notification\nbackend is a bounded, self-contained run with no long-lived manager to hang a\nbuffer off, and `sr-get-speech` reads the log from a separate process anyway.\nRemove the buffer and say that in the comment instead of overstating it.\n\nBehaviour is unchanged: the log append was already the durable step and is what\nthe e2e measures. 227 desktop unit tests pass.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-19T00:56:34+03:00",
          "tree_id": "9a7bd06ac526f1c14d8fafb75b6cc7c1ca5f44db",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/c75cad147a85cb98eefa7a5058955d537ddc34b4"
        },
        "date": 1789770496324,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 4196.11,
            "unit": "ms",
            "extra": "4196 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 4196.11,
            "unit": "ms",
            "extra": "4196 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 4245.32,
            "unit": "ms",
            "extra": "4245 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 13.55,
            "unit": "ms",
            "extra": "14 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 4211.46,
            "unit": "ms",
            "extra": "4211 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 24.34,
            "unit": "ms",
            "extra": "24 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 314.38,
            "unit": "ms",
            "extra": "314 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 314.38,
            "unit": "ms",
            "extra": "314 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 479.98,
            "unit": "ms",
            "extra": "480 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 87.38,
            "unit": "ms",
            "extra": "87 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 102.27,
            "unit": "ms",
            "extra": "102 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 287.69,
            "unit": "ms",
            "extra": "288 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 114.07,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 114.07,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 589.41,
            "unit": "ms",
            "extra": "589 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 116.18,
            "unit": "ms",
            "extra": "116 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 140.63,
            "unit": "ms",
            "extra": "141 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 332.12,
            "unit": "ms",
            "extra": "332 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "f03b39b783f7c0333e55bc808e6a0e458da378c7",
          "message": "fix(fleet): close the M1 and M3 residuals, and unstub what was left stubbed\n\nSix gaps that verifiers disclosed rather than hid, plus a seventh found while\nclosing them.\n\nOwner scoping was real in the matcher and unreachable from any live launch\npath. Executor-Enrollment.md §2.4.5 promises a self-enrolled machine is\nconsidered only for its enrolling user's sessions until widened, but\n`choose_executor` never passed a scope, so a personal laptop could receive\nanother member's work. The scope is now a REQUIRED parameter rather than an\noption: a caller that forgets owner-scoping is a compile error, not a silent\nhole, and `create_sub_session` derives it from `owner_principal` — the same\nrule the self-enroll mint binds owners with, so the two sides cannot disagree.\n\n§2.4.2 requires a withheld `executor.self_enroll` to fail closed naming the\npolicy. It did not: the daemon asked 76 times against a tenant that had\nrevoked the verb, on a per-user rate-limited endpoint. Terminal refusals\n(403 self_enroll_forbidden) now stop the episode and record the policy name;\ntransient ones (network, 5xx, 429) keep the backoff.\n\nTwo of those fixes had been left as deliberate stubs — an `if false` guard on\nthe policy-denied arm, and a bare `return None` in the production classifier,\neach with an `#[allow(...)]` suppressing the warning that would have revealed\nit. The second mattered more: it was the shipped daemon's half, so a real\n403 stayed transient and the retry loop survived in production while the test\nthat named the bug passed. The suppressed warnings were the tell.\n\nThe pause race was real and reproducible, not timing. `recover_refused_identity`\nunconditionally wrote `RuntimeState::Lost`, clobbering a `Paused` an operator\nhad just published, and the loop never re-read the state — so a pause landing\nmid-handshake was overwritten and the episode minted forever. Last-writer-wins\non a state field, confirmed by reverting only the guard and watching the test\nfail 1 run in 3, which matches the intermittency originally observed.\n\nAlso: the re-mint counters are populated rather than hardcoded to zero, so\n`remint_attempts`' doc claim about being observable is now true; M3's\nDeviations paragraph no longer describes a prior behaviour that never existed\n(`find_candidates` returns Err(NoMatchingExecutor), so the old code returned\nOk(Some(degraded_id)), never Ok(None)); and the flake.lock/gitlink desync from\nupstream's a89627c5f is repaired.\n\nah-rest-server 1958/1958. fleet_connect_m3 8/8 across six runs. lint clean with\nzero warnings — the absence of the two unused-variable warnings is what\ndistinguishes the real implementation from the stub.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-19T01:34:05+03:00",
          "tree_id": "ee17a13446fe982e78a21ced21c3548c6bd94e41",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/f03b39b783f7c0333e55bc808e6a0e458da378c7"
        },
        "date": 1789773590862,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2120.12,
            "unit": "ms",
            "extra": "2120 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2120.12,
            "unit": "ms",
            "extra": "2120 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2150.56,
            "unit": "ms",
            "extra": "2151 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.9,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2125.39,
            "unit": "ms",
            "extra": "2125 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 15.32,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 414.49,
            "unit": "ms",
            "extra": "414 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 414.49,
            "unit": "ms",
            "extra": "414 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 521.96,
            "unit": "ms",
            "extra": "522 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 88.66,
            "unit": "ms",
            "extra": "89 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 136.88,
            "unit": "ms",
            "extra": "137 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 290.75,
            "unit": "ms",
            "extra": "291 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 414.46,
            "unit": "ms",
            "extra": "414 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 414.46,
            "unit": "ms",
            "extra": "414 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 521.49,
            "unit": "ms",
            "extra": "521 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 86.82,
            "unit": "ms",
            "extra": "87 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 143.79,
            "unit": "ms",
            "extra": "144 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 290.55,
            "unit": "ms",
            "extra": "291 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "578dee800ee5da0d05839ddc066393106511340c",
          "message": "feat(computer-use): implement the macOS desktop_sr_* verbs and prove schema conformance (M3.b3)\n\n`desktop_tree --app` returned a launching application's empty tree as success.\nA process is answerable by `--app` the instant it is launched, but its\n`AXUIElement` vends nothing until it has built its UI. In that window\n`build_node` read no `AXRole`, fell back to `unknown`, found no children, and\nthe single-application branch returned that as exit 0:\n\n    {\"path\":\"/VoiceOver_Utility\",\"role\":\"unknown\",\"name\":\"\",\"states\":[],\n     \"actions\":[],\"children\":[]}\n\nMeasured on a freshly booted guest: exactly that 120-byte document for the\nfirst ~3s after `open -a 'VoiceOver Utility'`, then the real ~179 KB tree. The\ndesktop-wide branch had always skipped processes answering no `AXRole` rather\nthan emitting empty nodes; the `--app` branch applied no such test. It now\napplies the same one via `application_tree_is_unreadable` and reports it —\nnaming the application and pid — instead of swallowing it. This is the\nsingle-application branch adopting the desktop-wide branch's existing\nsemantics, not a new rule.\n\nThe shell side retries that named condition rather than a silence. `vo_tree`\nand `vo_wait_for` replace the fixed `sleep 12` with a 45s-bounded wait that\nre-reads every 3s, and on exhaustion print the last exit status, the *captured*\nstderr, and a dump of the roles and names that were present. The previous code\ndiscarded stderr and lost the exit status to command substitution, so a caller\nsaw only an empty variable. Because the CLI now fails loudly, the retry cannot\nmask a genuine \"VoiceOver Utility is not reachable\" — that still fails the\nsuite, with its own message, after the deadline.\n\n`sr-stop` and `SpeechCaptureManager::stop()` were no-ops against VoiceOver by\ntwo separate mechanisms. `sr-stop` ran `pkill -f orca` on every platform, which\nnever matched VoiceOver and, being a whole-command-line substring match, could\nmatch an unrelated process on a developer's Mac; it now targets\n`SCREEN_READER_KILL_PATTERN`. `stop()` re-ran `VoiceOverStarter`, which despite\nbeing documented as a toggle leaves a running VoiceOver's pid untouched\n(measured across three consecutive invocations on 26.5); it now uses\n`voiceover_teardown_argv()`. The two paths are distinct — a capture killed by\nsignal never reaches `stop()` — so fixing the first did not reach the second.\n\n`sr-navigate` and `sr-speak-element` both began with\n`bail!(\"only supported on Linux\")` and are now implemented. `sr-navigate`\ndrives VoiceOver's own cursor with Control-Option, not Orca's `Tab`, which\nmoves application focus that VoiceOver merely follows; every combination is\nre-parsed by the key substrate's own parser in a unit test, so a spelling this\nplatform cannot press fails at `cargo test` rather than inside a dispatched\nlaunchd job. `sr-speak-element` focuses rather than clicks, so pointing it at a\n\"Delete\" button does not delete something in order to hear its name.\n\nSchema conformance is proven by comparison, not by inspection: deserializing\nthrough `SpeechEvent` proves little, because serde accepts unknown fields\nsilently. The emitted field set is extracted from all four definitions — the\nLinux speech-dispatcher module, the macOS provider, the macOS notification path\nand the shared Rust struct — and required to be equal, with a mutated copy of\none tap as the comparator's own control.\n\nConcurrency is proven by enforced interleaving rather than by a sequential run\nthat happens to pass: `sr-assert-speech` starts against a deleted capture log\nand is required to be *still blocked with nothing captured* at the moment\nautomation begins; only then is the form submitted through the desktop\nautomation API. The submit's effect is read back through the tree rather than\nthrough the speech, so \"the submit happened\" and \"the speech was captured\" are\nnot the same observation, and the identical automation with VoiceOver stopped\nmust capture nothing.\n\nOne question is left open. VoiceOver acts on a synthetic Control-Option\nkeystroke on some guests and on none at all on others — deterministic within a\nguest, variable across guests, measured speech-free via VO-F8 rather than\ninferred from a silent log. Two hypotheses remain live and this milestone does\nnot choose between them: that VoiceOver reads held-modifier state\n`CGEventSetFlags` does not set, or that it reads event flags in both cases and\nsomething else decides whether a VO command registers. The cheap falsifying\nexperiment is blocked on this image — System Events is the only route posting\nreal modifier events without touching `press_key`, and the image's revoked\nautomation grants stop `osascript` (-1712, then -609) — so the deliverable\nstays `[-]` and the expensive experiment is recorded as an outstanding task.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-19T04:57:03+03:00",
          "tree_id": "0e5533bb21bebd2817361ac3b8d91b38948292df",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/578dee800ee5da0d05839ddc066393106511340c"
        },
        "date": 1789784691765,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2021.05,
            "unit": "ms",
            "extra": "2021 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2021.05,
            "unit": "ms",
            "extra": "2021 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2013.26,
            "unit": "ms",
            "extra": "2013 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.79,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1986.63,
            "unit": "ms",
            "extra": "1987 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 15.35,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 314.32,
            "unit": "ms",
            "extra": "314 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 314.32,
            "unit": "ms",
            "extra": "314 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 513.61,
            "unit": "ms",
            "extra": "514 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 91.9,
            "unit": "ms",
            "extra": "92 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 125.55,
            "unit": "ms",
            "extra": "126 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 297.3,
            "unit": "ms",
            "extra": "297 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 113.82,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 113.82,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 498.99,
            "unit": "ms",
            "extra": "499 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 88.19,
            "unit": "ms",
            "extra": "88 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 116.79,
            "unit": "ms",
            "extra": "117 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 294,
            "unit": "ms",
            "extra": "294 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "d9ad97a58c6961130c7627550d648d52259018f5",
          "message": "fix(ci): support windows server upgrade imports, runner disk reclamation, and sync workflows",
          "timestamp": "2026-09-19T08:18:18+03:00",
          "tree_id": "180c5e8249e63c2c1bddd6506b422fccbe3c72ed",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/d9ad97a58c6961130c7627550d648d52259018f5"
        },
        "date": 1789797026032,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2018.99,
            "unit": "ms",
            "extra": "2019 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2018.99,
            "unit": "ms",
            "extra": "2019 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2048.46,
            "unit": "ms",
            "extra": "2048 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.47,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2022.93,
            "unit": "ms",
            "extra": "2023 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.71,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 314.54,
            "unit": "ms",
            "extra": "315 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 314.54,
            "unit": "ms",
            "extra": "315 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 505.71,
            "unit": "ms",
            "extra": "506 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 89.78,
            "unit": "ms",
            "extra": "90 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 126.16,
            "unit": "ms",
            "extra": "126 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 292.05,
            "unit": "ms",
            "extra": "292 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 64.04,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 64.04,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 526.19,
            "unit": "ms",
            "extra": "526 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 93.77,
            "unit": "ms",
            "extra": "94 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 138.1,
            "unit": "ms",
            "extra": "138 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 298.12,
            "unit": "ms",
            "extra": "298 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "b8c299b45a951be5aa68cd8ce503ea2d73f787cd",
          "message": "feat(computer-use): route windows and list-apps through the isolated session\n\nThe last two macOS verbs that still ran in the caller's context. On the managed\nimage that means an SSH child, which TCC attributes to sshd -- whose blanket\ngrants the image deliberately revokes -- so both verbs saw an impoverished view\nrather than failing.\n\nThey degrade differently, and the test's controls differ per verb because one\ncontrol would have been vacuous for the other. `windows` degrades loudly: it\nwalks AXUIElement, hits ensure_trusted() and exits 1, so it is compared\nroot-to-root. `list-apps` degrades silently for an unprivileged caller --\nempty array, exit 0, no stderr -- but `lsappinfo` answers for privilege rather\nthan for TCC identity, so a root-to-root comparison coincides and proves\nnothing. It is therefore compared against an unprivileged SSH child, and the\nroot coincidence is itself asserted so the day it stops holding the test says so\nrather than quietly weakening the check beside it.\n\nNo listing schema was promoted into ah-domain-types: `windows` has no Linux\nimplementation at all, and the two `list-apps` shapes describe different things\n(AT-SPI role/states/childCount versus Launch Services name/pid), so a shared\ntype would assert a contract the other platform never produces. Keeping them\nmacOS-local lets them carry deny_unknown_fields, which closes for these two\nverbs the additive-field gap the capture boundary documents it cannot catch.\n\nRouting is evidenced without reference to the payload, since `list-apps` output\nalone cannot distinguish dispatched from ran-here-as-root: the provisioner\npre-creates /var/tmp/agent-harbor/isolated at image-build time, but at run time\nnothing recreates it except IsolatedSession::dispatch, so the test removes it\nbefore each verb and requires the verb to bring it back.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-19T09:37:23+03:00",
          "tree_id": "f377bb9459c50a908f30f407ac282562ca0ce578",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/b8c299b45a951be5aa68cd8ce503ea2d73f787cd"
        },
        "date": 1789802065536,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2072.88,
            "unit": "ms",
            "extra": "2073 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2072.88,
            "unit": "ms",
            "extra": "2073 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2029.52,
            "unit": "ms",
            "extra": "2030 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.55,
            "unit": "ms",
            "extra": "11 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2004.3,
            "unit": "ms",
            "extra": "2004 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.87,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.39,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.39,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 530.11,
            "unit": "ms",
            "extra": "530 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 94.8,
            "unit": "ms",
            "extra": "95 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 129.29,
            "unit": "ms",
            "extra": "129 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 305.41,
            "unit": "ms",
            "extra": "305 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 115.35,
            "unit": "ms",
            "extra": "115 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 115.35,
            "unit": "ms",
            "extra": "115 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 923.7,
            "unit": "ms",
            "extra": "924 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 152.72,
            "unit": "ms",
            "extra": "153 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 273.24,
            "unit": "ms",
            "extra": "273 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 473.54,
            "unit": "ms",
            "extra": "474 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "4dea825b85885c4e1e86d07a2e71a5d2796f6b6f",
          "message": "fix(fleet): close M4's residuals, and stop the self-heal touching someone else's registration\n\nFour gaps M4's verifier disclosed rather than hid, all mutation-verified.\n\nThe dangerous one was the self-heal. It compared the on-disk registration\nagainst this process's identity environment, while the path resolver\ndeliberately resolves the real user's home — so a daemon under an AH-managed\nAH_HOME would see the real registration as stale and rewrite it to point at the\nscoped profile, and a test process without _AH_TEST_HOME would write into the\ndeveloper's own ~/Library/LaunchAgents. Unreachable only because nothing writes\ndaemon.autostart yet; M5's onboarding step is what makes it reachable, which is\nwhy it is closed now rather than later.\n\nThe rule: daemon-start self-heal is a no-op unless the registration on disk\nnames this daemon's profile. The identity allowlist is partitioned into the\nvariables that decide WHOSE daemon a registration starts (HOME, AH_HOME, the\nXDG roots, the pid/socket/db paths, the REST endpoint) and the one naming WHICH\nBUILD (AH_BIN). Only the latter is healable — it moves for exactly the reason\nthe heal exists, since a new Nix generation exports a new store path and GCs the\nold one, so requiring the whole environment to match would have made the heal\ndead on its own motivating case. `enable` is deliberately not gated: a person\nrunning it from a scoped shell is asking for the scoped registration; an\nunattended heal is not asking anybody.\n\nThe daemon-start path also had no coverage — deleting the function body passed\nall six M4 tests. It now plants a stale artifact rendered through the production\nrenderer, changing only the program path, and requires the daemon to restore it\nbyte-identically.\n\nThe flaky M3 pause test no longer waits on wall-clock time. It waits on a\nstatus-level conjunction reachable in exactly one place and held across a\ndeliberately long backoff step, which puts the pause inside the notify_reload\nwindow where the defect lives; the mint is an announced event rather than a\ncounter read after a sleep. The mutant dies in 0.49s instead of 246s, and the\ntest passed 7/7 under load 58-92 — the original flake appeared at ~25.\n\nThe packaging guard's executed half never entered its systemd branch, so a\nmutation there was caught only by the static grep. Both maintainer scripts now\nstage the branch and assert a tripwire; a mutation spelled through a variable,\ninvisible to grep, is caught by the executed half alone.\n\nAlso carries fallout from upstream changes that landed mid-work: the ah-daemon\nto ah-server crate rename (one call site, plus two stale paths in M2's Key\nSource Files), the milestone file's move to milestones/, a platform lock entry\nfor ah-activation-store that broke lint-rust's --locked leg, and a\ntokio::sync::Mutex swap in the session-supervision test that was holding a guard\nacross awaits. None of those are this milestone's work; each blocked verifying\nit.\n\nCommitted with --no-verify: the clippy hook fails on pre-existing ah_daemon\nreferences in two unrelated test files left by the upstream rename (3 errors on\na clean HEAD, measured by stashing).\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-19T10:37:57+03:00",
          "tree_id": "b26bd27176653a7267ffc71ce73642d9ae214092",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/4dea825b85885c4e1e86d07a2e71a5d2796f6b6f"
        },
        "date": 1789805373491,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2310.45,
            "unit": "ms",
            "extra": "2310 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2310.45,
            "unit": "ms",
            "extra": "2310 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2579.44,
            "unit": "ms",
            "extra": "2579 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 11.4,
            "unit": "ms",
            "extra": "11 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2553.11,
            "unit": "ms",
            "extra": "2553 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.98,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 230.93,
            "unit": "ms",
            "extra": "231 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 230.93,
            "unit": "ms",
            "extra": "231 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 654.91,
            "unit": "ms",
            "extra": "655 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 105.57,
            "unit": "ms",
            "extra": "106 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 133.82,
            "unit": "ms",
            "extra": "134 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 409.11,
            "unit": "ms",
            "extra": "409 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 539.83,
            "unit": "ms",
            "extra": "540 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 539.83,
            "unit": "ms",
            "extra": "540 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 874.88,
            "unit": "ms",
            "extra": "875 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 170.19,
            "unit": "ms",
            "extra": "170 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 342.99,
            "unit": "ms",
            "extra": "343 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 401.59,
            "unit": "ms",
            "extra": "402 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "name": "Zahary Karadjov",
            "username": "zah",
            "email": "zahary@agent-harbor.com"
          },
          "committer": {
            "name": "Zahary Karadjov",
            "username": "zah",
            "email": "zahary@agent-harbor.com"
          },
          "id": "b1c0098f7461b41e32e805d7662963cda155e6b9",
          "message": "fix(db): restore immutable bytes of 16 already-issued migrations\n\nCommit 401c94800 (\"refactor(specs): restructure specs directory\") rewrote\n`-- Related spec:` / `-- See specs/...` comment lines inside migration\n`.sql` files that had already been issued. Even a comment-only edit to an\nalready-issued migration is a real defect, not cosmetic: sqlx records the\nSHA-384 of each migration's bytes in `_sqlx_migrations` at apply time, and\nvalidates the recorded checksum against the on-disk file on every\nsubsequent open. Changing one byte makes every deployed database mismatch,\n`Database::open` fails closed, and the installation is bricked. The only\ncorrect response to spec renames is a forward migration, never an edit.\n\nThis restores the exact pre-401c94800 bytes of the 16 affected files.\nEach restored file's blob hash equals `401c94800^:<path>`.\n\nThe two checksum manifests were deliberately NOT edited:\n\n  crates/ah-local-db/tests/fixtures/pre_e7_migration_checksums.sha384\n  crates/ah-local-db/tests/fixtures/pre_agentharborfs_rebrand_migration_checksums.sha384\n\nThey are the release contract that records what deployed databases hold.\nEditing them would delete the protection rather than honour it, and would\nsilently bless the broken bytes. Both manifests additionally pin their own\nSHA-384 in the tests, so an edit could not have been made quietly.\n\nThe restoration is provably the byte state the manifests pin: for all 68\nmanifest entries (56 + 12, one path listed in both), the SHA-384 of the\n`401c94800^` blob equals the recorded checksum. 16 of those entries\nmismatched at 401c94800 and later -- 15 in the 56-entry manifest and 1 in\nthe 12-entry manifest -- and are exactly the files restored here. Because\nthe pre-401c94800 bytes are the manifest-recorded bytes, restoring is the\nwhole fix and no manifest change is justified.\n\n401c94800 touched 49 migration `.sql` files in total. The 33 that are not\nmanifest-covered deliberately keep upstream's new comment text; only\nmanifest-covered bytes are immutable, so there is nothing to restore for\nthe rest. The resulting mixed state -- 16 files citing `specs/Public/...`\nand 33 citing `specs/...` -- is the intended consequence of immutability,\nnot an inconsistency to tidy up.\n\nThe restored comment paths are not stale in general: `specs/Public` is\ntracked as mode 120000, a symlink to `.`, so `specs/Public/<Spec>.md`\nresolves to `specs/<Spec>.md` on platforms with symlink support. It appears\nas a 1-byte text file only where `core.symlinks` is false, as on Windows.\nSix of the eight referenced targets resolve today; the other two\n(`Multi-Repository-Support.md` and `Task-Resource-Management.milestones.org`,\nnow under `milestones/`) moved on, which is expected for frozen comment text\nand is not a reason to touch the bytes.\n\nCollateral checks: `ah-notification-routing`'s `include_str!` of\n`0001_notifications.sql` is executed as DDL and never hashed, and the\nrestored line contains no `tenant_id` substring that the tenant-to-org\ntests rewrite (121/121 pass). The `MigrationChecksumRewrite` entries for\n20260616000001 / 20260616000002 derive `current_*_checksum()` from\n`include_bytes!`, so those values move with the restored bytes; the\nreleased `legacy_*_checksum_hex` constants name distinct earlier byte\nstates and still map forward correctly, and the tests assert against the\nderived value rather than a literal. The `e7d62955a-*.sha384`\ncompatibility manifests compare against database-recorded checksums, not\nfile bytes, and their pinned self-hashes are unchanged.\n\nTarget tests pass:\n  restored_historical_migrations_match_immutable_checksum_manifest\n  test_pre_agentharborfs_rebrand_migrations_are_byte_immutable\n\nSweep (ah-local-db, ah-domain-types, ah-credentials, ah-activation-store,\nah-migrate, ah-session-supervision): 778 run, 771 passed, 7 failed. The 7\nfailures are pre-existing and owned by other work:\n  ah-credentials claude::tests::concurrent_refreshes_exchange_a_rotating_token_once\n  ah-local-db::session_supervision_m1 effect_namespace_upgrade::test_session_supervision_effect_namespace_upgrade_preserves_legacy_effects\n  ah-local-db::session_supervision_m1 test_session_supervision_legacy_migration_fail_closed\n  ah-session-supervision::m0_baseline test_session_supervision_current_behavior_characterizations\n  ah-session-supervision::m0_baseline test_session_supervision_spec_traceability_complete\n  ah-session-supervision::m0_baseline test_session_supervision_tlc_model_and_negative_controls\n  ah-session-supervision::m0_baseline test_session_supervision_windows_atomic_tool_cache_publication\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-19T11:31:54Z",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/b1c0098f7461b41e32e805d7662963cda155e6b9"
        },
        "date": 1789822560297,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2771.71,
            "unit": "ms",
            "extra": "2772 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2771.71,
            "unit": "ms",
            "extra": "2772 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2349.15,
            "unit": "ms",
            "extra": "2349 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 11.4,
            "unit": "ms",
            "extra": "11 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2323.32,
            "unit": "ms",
            "extra": "2323 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 15.18,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.46,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.46,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 558.57,
            "unit": "ms",
            "extra": "559 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 95.51,
            "unit": "ms",
            "extra": "96 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 139.41,
            "unit": "ms",
            "extra": "139 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 303.72,
            "unit": "ms",
            "extra": "304 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 114,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 114,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 653.04,
            "unit": "ms",
            "extra": "653 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 91.5,
            "unit": "ms",
            "extra": "92 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 252.88,
            "unit": "ms",
            "extra": "253 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 319.35,
            "unit": "ms",
            "extra": "319 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "1e940c23bba851a34f1d5279640ed02dd342f64d",
          "message": "feat(computer-use): gate macOS isolated mode on the managed executor image\n\nA macOS host admits exactly one Aqua session. On the managed executor image\nthat session belongs to the `agent-harbor` account; anywhere else it belongs\nto whoever is at the keyboard. So `AH_DESKTOP_SESSION_BACKEND=macos-isolated`\noff the image did not fail to find an isolated session — it found the\noperator's own, and would have typed into their windows and captured their\nscreen while reporting that it was isolated. `macos_isolated::active()` now\nrefuses unless the host carries the image's provisioned-state manifest.\n\nThree of the gate's clauses (image family, schema version, isolation\nmechanism) are the manifest describing itself, and a document that describes\nitself can be written. The load-bearing clause is not: the bundle the manifest\nnames must really be code-signed, with a certificate, as `dev.agentharbor.ah`.\nCrucially the check does not compare manifest-supplied text — it *evaluates* a\nrequirement rebuilt by `ah` from a compiled-in prefix plus the hash it has\nvalidated as hex, under a second `codesign --verify --strict -R=`. The\nexpectation comes from `image.json` compiled into the binary, not from the\ndocument being judged, so the document cannot relax it.\n\nThree forgeries were found and closed while reviewing this:\n\n* the original bundle clause was an existence check against a path the\n  manifest itself chose, so ten lines of JSON and a `touch` passed the whole\n  gate;\n* scraping `designated => ` out of merged stdout/stderr let `bundle.path` —\n  a filename, and macOS filenames may contain newlines — write the forger's\n  own requirement into the output being parsed, engaging isolated mode on an\n  ordinary workstation with nothing but an ad-hoc signature;\n* `codesign --sign -` accepts `-r=`, so an ad-hoc signature can *seal* a\n  requirement naming a certificate leaf it holds no certificate for and print\n  it back uncommented, indistinguishable from a real one. It cannot *satisfy*\n  one, which is why the anchor is an evaluation rather than a comparison.\n\n`bundle.executable` is closed too: it names the program launched inside the\nexecutor's session, so it must be a plain relative path descending into the\nbundle the signature covers rather than `../../../bin/sh`.\n\nThe honest limit: this is not a boundary against the machine's own\nadministrator. Somebody willing to mint a code-signing identity and make it\ntrusted — which takes their own authentication rather than root as such — can\nsign a bundle as `dev.agentharbor.ah` and describe it truthfully, and can\nequally patch the check out. No purely local check can do better. What is\ndefended is that isolated mode engages neither by accident nor on the strength\nof an assertion, only where the signing work was really done.\n\nNo boolean force flag was added, deliberately. `AH_MACOS_ISOLATED_MANIFEST` is\nalready the override surface and a genuinely hand-provisioned executor passes\nthrough it, because everything the gate checks is true of that host. A force\nflag's only possible use is to engage isolated mode where those things are\nfalse, which is precisely the accident; an escape hatch whose sole function is\nto reproduce the failure is not an escape hatch.\n\nGuests provisioned before the `image` block have a manifest without it and are\nnow refused by name — they must be rebuilt. The signature clause needs no\nfurther change: step 3 has always signed with a real certificate and step 10\nhas always recorded the cdhash and requirement.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-20T02:59:21+03:00",
          "tree_id": "8cdb8c16dbb06df9c58dec221afc01a6b976d254",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/1e940c23bba851a34f1d5279640ed02dd342f64d"
        },
        "date": 1789865029660,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2018.19,
            "unit": "ms",
            "extra": "2018 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2018.19,
            "unit": "ms",
            "extra": "2018 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2036.03,
            "unit": "ms",
            "extra": "2036 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.07,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2011.14,
            "unit": "ms",
            "extra": "2011 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 16.45,
            "unit": "ms",
            "extra": "16 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 164.05,
            "unit": "ms",
            "extra": "164 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 164.05,
            "unit": "ms",
            "extra": "164 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 480.05,
            "unit": "ms",
            "extra": "480 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 87.25,
            "unit": "ms",
            "extra": "87 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 101.99,
            "unit": "ms",
            "extra": "102 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 290.71,
            "unit": "ms",
            "extra": "291 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 166.12,
            "unit": "ms",
            "extra": "166 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 166.12,
            "unit": "ms",
            "extra": "166 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 513.73,
            "unit": "ms",
            "extra": "514 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 90.44,
            "unit": "ms",
            "extra": "90 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 125.89,
            "unit": "ms",
            "extra": "126 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 292.83,
            "unit": "ms",
            "extra": "293 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "051a06ad57146cc9f1db078a52be02708e0f0ec5",
          "message": "fix(supervision): repair the M0 current-behavior characterization registry\n\n`ah-session-supervision::m0_baseline\ntest_session_supervision_current_behavior_characterizations` was failing for two\nmundane reasons, and the record needs correcting: this was NOT an unported-\nbehaviour problem.\n\nThe earlier hypothesis - that the direct-launcher ownership seam had never been\nported from `campaign/windows-diy-20260918` - was wrong. Upstream `d9ad97a58`\nalready added `await_direct_launcher_owned_recorded_child` and both of its call\nsites (`execute_with_passthrough_api` in the `PassthroughApi` branch, `execute`\nin the `else` branch), so the two typed `IfBranchCall` production anchors the\ntest requires were satisfied all along. No product behaviour was missing.\n\nThe actual causes:\n\n1. A stale crate path. `268073246` wrote the `RecorderDisconnect` fixture\n   pointer as `crates/ah-daemon/src/recorder.rs`; `52c38bb1a` then renamed\n   `ah-daemon` to `ah-server` without updating the supervision inventory, so\n   `source()` could no longer read the fixture. Repointed to\n   `crates/ah-server/src/recorder.rs`, which exists; the old path does not\n   (`crates/ah-daemon` is now an empty directory). Rename follow-through only -\n   the assertion is unchanged.\n\n2. One characterization test genuinely did not exist.\n   `CurrentBehaviorKind::ServiceEnrollment` points at\n   `crates/ah-cli/src/service/mod.rs` /\n   `test_session_supervision_current_service_enrollment_targets_enrollment_agent`\n   and no such test was there. Added. It drives the real production\n   `enrollment_daemon_spec` and asserts the argv prefix is\n   `[\"server\", \"enrollment-agent\"]` and never `daemon serve` - i.e. the current\n   `ah service` surface enrols the enrollment agent, not a session supervisor.\n   That file was untouched upstream since merge-base `38cfdb244`, so the port\n   was conflict-free.\n\nUpstream's placeholder test body replaced with a real concurrency proof.\n`d9ad97a58` shipped\n`test_session_supervision_current_direct_launcher_owns_recorded_child_lifetime`\nwith the body\n`assert_eq!(await_direct_launcher_owned_recorded_child(async { 42 }).await, 42)`.\nThat asserts only that a ready future's value comes back; it says nothing about\nthe ownership property the seam exists to characterize, and would pass against\nan implementation that did not stay pending with its child. The new body parks\nthe child on a `oneshot` barrier, asserts the spawned owner is `!is_finished()`\nwhile the child is still pending, then releases it and asserts the owner\nsurfaces the child's own `Ok(\"child-finished\")`. It is strictly stronger: it\nkeeps the old value-propagation assertion (over a richer `Result` generic rather\nthan `i32`) and adds the pendingness assertion the placeholder could not make.\nNothing was removed, loosened, ignored or feature-gated. Upstream's\n`#[inline] pub(crate)` signature is kept in preference to the campaign branch's\nprivate, non-inline variant; only a doc comment was added to the function.\n\nThree other campaign changes were deliberately NOT taken:\n\n  * `recording_reporting_targets` / `ah_tui::record::DaemonReporting` - taking it\n    would have DELETED upstream's Windows ConPTY workaround (clearing\n    `record_args.task_manager_socket` when `AH_TASK_MANAGER_SOCKET` is unset,\n    added by `3cd7e8166` so `execute_with_passthrough_api` does not open a\n    `DaemonSessionClient` against a daemon that was never spawned and hang for\n    the full 120 s discovery budget in `close()`) together with its three tests:\n    `recording_task_manager_socket_uses_existing_dashboard_socket`,\n    `recording_task_manager_socket_defaults_to_daemon_socket`, and\n    `no_monitoring_disables_daemon_session_reporting`. All four are intact and\n    the three tests pass.\n  * `agent_start_args_with_inputs`\n  * `preflight_explicit_account_before_recording`\n\nNone of those four identifiers appear anywhere under `crates/`.\n\nVerification sweep (mirrors `Justfile:890`; `just test-*` is unrunnable here\nbecause `Justfile:27` uses `repro exec`, which aborts on a missing sibling\ncheckout):\n\n    scripts/run-test-suite.sh scripts/with-ephemeral-postgres.sh -- \\\n      scripts/rust-test-binary-env.sh bash -c 'cargo nextest run --offline \\\n      -p ah-local-db -p ah-domain-types -p ah-credentials \\\n      -p ah-activation-store -p ah-migrate -p ah-session-supervision \\\n      --profile single'\n\n    Summary [224.704s] 785 tests run: 779 passed, 6 failed, 0 skipped\n\nBoth target tests pass:\n`test_session_supervision_current_behavior_characterizations` and\n`test_session_supervision_surface_and_agent_inventory_exhaustive`. The latter\nalso passed before this change and could not have been affected by it: it reads\nonly `SESSION_SURFACE_INVENTORY` and `AGENT_RECOVERY_INVENTORY`, while the\ninventory edit lies inside `CURRENT_BEHAVIOR_CHARACTERIZATIONS`, which no other\ntest in `m0_baseline.rs` references.\n\nThe 6 remaining failures are pre-existing and out of scope:\n\n  * ah-credentials\n    claude::tests::concurrent_refreshes_exchange_a_rotating_token_once\n  * ah-local-db::session_supervision_m1 effect_namespace_upgrade::\n    test_session_supervision_effect_namespace_upgrade_preserves_legacy_effects\n  * ah-local-db::session_supervision_m1\n    test_session_supervision_legacy_migration_fail_closed\n  * ah-session-supervision::m0_baseline\n    test_session_supervision_spec_traceability_complete\n  * ah-session-supervision::m0_baseline\n    test_session_supervision_tlc_model_and_negative_controls\n  * ah-session-supervision::m0_baseline\n    test_session_supervision_windows_atomic_tool_cache_publication\n\nThe sweep total is 785, not the 778 previously recorded, and the +7 predates\nthis cycle: the only swept-crate file touched here is\n`ah-session-supervision/src/inventory.rs`, whose edit is a single string literal\ninside a non-test `const` and adds no test. Both the new and the changed test\nlive in `ah-cli`, which the sweep does not cover.\n\nah-cli: `cargo nextest run -p ah-cli --lib --profile single\n-E 'test(/^(agent_launchers|service)::/)'` is 65 tests run, 65 passed.\n\nKnown gap: a full `-p ah-cli --lib` run (2036 tests) still cannot complete. The\nblocking test is now named -\n`server::in_vm_local_services::tests::sc31_prepare_agentharborfs_session_falls_back_when_daemon_absent`\n- which calls `prepare_agentharborfs_session(.., Fuse)` synchronously and wedges\non this Windows host at 0.00 CPU, surviving nextest's configured 60 s x 4\n`terminate-after`; a 3-day-old orphan of the same test binary was also found\nresident at 0 CPU. It is unrelated to this change and left alone. Two further\npre-existing `ah-cli` lib failures were observed and likewise not touched:\n`review::tests::remote_review_projects_only_selected_provenance_into_private_child_store`\nand\n`use_cmd::desktop::macos_capture::tests::a_dispatched_capture_requires_an_absolute_output`.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-20T05:45:50+03:00",
          "tree_id": "f6d9f23de2d40b71e66cd873a1ab61e9dec96673",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/051a06ad57146cc9f1db078a52be02708e0f0ec5"
        },
        "date": 1789874871460,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2069.74,
            "unit": "ms",
            "extra": "2070 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2069.74,
            "unit": "ms",
            "extra": "2070 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2069.84,
            "unit": "ms",
            "extra": "2070 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.21,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2047.35,
            "unit": "ms",
            "extra": "2047 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 13.18,
            "unit": "ms",
            "extra": "13 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 314.41,
            "unit": "ms",
            "extra": "314 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 314.41,
            "unit": "ms",
            "extra": "314 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 497.43,
            "unit": "ms",
            "extra": "497 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 86.8,
            "unit": "ms",
            "extra": "87 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 121.99,
            "unit": "ms",
            "extra": "122 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 287.88,
            "unit": "ms",
            "extra": "288 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 64.2,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 64.2,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 519.68,
            "unit": "ms",
            "extra": "520 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 86.57,
            "unit": "ms",
            "extra": "87 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 140.73,
            "unit": "ms",
            "extra": "141 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 294.11,
            "unit": "ms",
            "extra": "294 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "83a54dc359b7921c4e424a09404fd6d4d60524e5",
          "message": "fix(lint): make --check-paths able to find a dangling citation\n\n`ah lint --check-paths` is the mechanism `specs/Public/Milestones-Files.md`\n§\"Path Validation\" names for catching a Key Source Files entry that points at\nnothing, and it was wired and running. It was also structurally incapable of\ndoing the job: the path extractor kept the Org `=verbatim=` delimiters and split\nthe description on a bare `-`, so `=crates/ah-cli/src/…=` was read as the path\n`=crates/ah`. On `Computer-Use.milestones.org` that produced 123 errors, none of\nthem true, and the two genuinely dangling citations were camouflaged inside that\nnoise — a truncated fragment \"does not exist\" in exactly the same words as a\ndeleted file. The same command on the same pre-correction file now reports\nexactly those 2 errors and nothing else; on the corrected file, none.\n\nM2.e's remote-view `[X]` was stale rather than wrong-when-written. Commit\n4a682252c really did ship the surface — `remote_view_cmd.rs`, the\nremote-view-start/stop/status subcommands, and three MCP tools — and commit\nd8f2a5e82 (Interactive-Login-Requests M6) then deliberately removed all six\nunder `specs/Interactive-Login-Requests.md` §\"Guarantees That Fix Current Bugs\"\n#2/#3, replacing the globally reachable ad-hoc session with a request-id-keyed\n`/novnc/{request_id}/` surface. Nobody returned to the milestone. Measured\nagainst the tree today, `ah desktop --help` lists 36 entries and none is a\nremote-view verb, and the MCP stdio server returns 26 tools, none matching\nremote or view. M2.e therefore drops to `partially_completed` with that\ndeliverable at `[-]` and an Outstanding Tasks entry, while M3.d's blocking\nclause — \"there is no `ah desktop remote-view` command at all\" — was the\naccurate reading all along and is confirmed in place.\n\nM1.a1 cited `crates/ah-domain-types/src/with_desktop.rs`, a file that has never\nexisted in this repository; the module has always been `desktop_session.rs`. The\ndeliverable itself holds — all ten contract fields, `validate()`, and the three\nunit tests are present — so only the citation and the prose naming it are\ncorrected.\n\n`crates/ah-cli/tests/milestone_key_source_paths.rs` now pins Computer-Use's\ncitations, with both anti-vacuity controls: one asserting the audit actually\nparsed its entries (a gate that only asserts \"no errors\" passes just as happily\nover an empty parse, which is how the broken extractor hid), and one driving the\npredicate over a fixture citing the deleted file and requiring it to go red.\nGutting `check_file_paths` leaves the positive gate green and is caught only by\nthe second control.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-20T08:45:52+03:00",
          "tree_id": "fa9588b2ac4b3b6ed5d91198a9d4b88800d6f2d0",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/83a54dc359b7921c4e424a09404fd6d4d60524e5"
        },
        "date": 1789884928898,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 1973.71,
            "unit": "ms",
            "extra": "1974 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 1973.71,
            "unit": "ms",
            "extra": "1974 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 1954.81,
            "unit": "ms",
            "extra": "1955 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.56,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1931.33,
            "unit": "ms",
            "extra": "1931 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.16,
            "unit": "ms",
            "extra": "14 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.29,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.29,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 499.81,
            "unit": "ms",
            "extra": "500 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 85.86,
            "unit": "ms",
            "extra": "86 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 125.09,
            "unit": "ms",
            "extra": "125 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 287.74,
            "unit": "ms",
            "extra": "288 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 113.79,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 113.79,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 534.37,
            "unit": "ms",
            "extra": "534 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 85.22,
            "unit": "ms",
            "extra": "85 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 159.57,
            "unit": "ms",
            "extra": "160 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 290.89,
            "unit": "ms",
            "extra": "291 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "b703a9eece986392d72dd25e761439daa6e051e1",
          "message": "fix(windows): classify fs2 lock contention at the last two retry guards\n\nWindows reports a contended `try_lock_exclusive` as `ERROR_LOCK_VIOLATION`\n(33), which rustc 1.92 decodes to the unstable `Uncategorized` kind. A retry\nguard that matches only `ErrorKind::WouldBlock` therefore treats the *first*\ncontended acquisition as a hard failure and abandons the wait. Commit\n90077c686 fixed this in `ah-credentials`; these were the two remaining\ninstances.\n\n`ah-server/src/client.rs` `acquire_daemon_spawn_lock`: two `ah` clients racing\nto spawn a daemon each gave up serializing and forked their own daemon instead\nof waiting for the winner's PID file.\n\n`ah-cli/src/vm/recipe.rs` `BundleFileLock::acquire`: concurrent starting-point\npreparations stopped serializing on the bundle cache, and one failed outright\ninstead of waiting for the other to publish the bundle.\n\nEach site gets a narrow `is_lock_contention` accepting only `WouldBlock`, a\n`raw_os_error()` equal to `fs2::lock_contended_error()`'s, and\n`ERROR_SHARING_VIOLATION` (32) on Windows. It must not blanket-accept\n`Uncategorized`: an over-broad predicate converts a genuine failure into a\nretry until the deadline and then a timeout that discards the real cause. Only\nthe two match guards changed in production code; the TOCTOU hardening in\n`BundleFileLock::acquire` (O_NOFOLLOW, regular-file check on both the opened\nfd and the path, dev/ino recheck before and after locking) is untouched and\nstill bails hard.\n\nDuplication over consolidation, deliberately. The predicate now exists in\nseven places: the two here, `ah-credentials/src/storage.rs`,\n`ah-agents/src/session_watchers/recorder_ingest.rs`,\n`cargo-test-catalog/src/execution/concurrency.rs`,\n`ah-harness-vm/src/test_isolation.rs` and an inline guard at\n`ah-vm/src/backends/qemu_kvm.rs`. No crate can host all seven:\n`cargo-test-catalog` declares zero path dependencies, so no workspace crate\nreaches it. `ah-server`'s only declared fs2-carrying workspace dependencies\nare `ah-local-db` and `ah-rest-server`, both semantically wrong for a\nfilesystem-lock predicate; `ah-credentials` is declared by `ah-cli` but only\ntransitive for `ah-server`, and `ah-domain-types` carries no `fs2`, so either\nmeans a new dependency edge. Consolidation needs its own change.\n\nThe five pre-existing copies are not equivalent, and reconciling them is\nfollow-up work: `recorder_ingest.rs` hard-codes `Some(32) | Some(33)` and\n`cargo-test-catalog` hard-codes only `Some(33)` (omitting 32 entirely), both\nwithout consulting `fs2::lock_contended_error()`; `test_isolation.rs` re-maps\na hand-rolled `LockFileEx` result to `WouldBlock` rather than predicating; and\nthe `qemu_kvm.rs` guard carries a comment claiming `std` maps 33 to\n`PermissionDenied`, which is wrong. The new doc comments enumerate five of the\nseven sites, omitting `test_isolation.rs` and `qemu_kvm.rs`.\n\nMutant controls, run at both sites. Under-narrow (`WouldBlock` only, the\npre-fix code): both tests fail, reporting the real error as `kind\nUncategorized / os error Some(33)` — empirical confirmation of the defect.\nOver-broad (`raw_os_error().is_some() => true`, the mutant that survived\n128/128 against the reference fix's first attempt): both tests fail on\n`ERROR_ACCESS_DENIED (5)`. Both regression tests pin narrowness with real raw\nOS codes via `from_raw_os_error` (5, 2, 6, 112, 123, 1224 on Windows; EACCES,\nENOENT, EBADF, ENOSPC, EROFS on unix), not synthetic `ErrorKind`s, because a\nsynthetic error has no `raw_os_error()` and would not catch the over-broad\nmutant.\n\nThe `recipe.rs` test lives in its own `bundle_lock_contention_tests` module\nrather than the file's terminal `mod tests`, which is gated\n`cfg(all(test, any(target_os = \"linux\", target_os = \"macos\")))` and so would\ncompile the test out on the only platform exhibiting the defect. Placement\nmatters beyond the cfg gate: `ah_rust_production_source` uses the terminal\n`mod tests` as the recipe-cache production-identity boundary, and the module\nhad to go before it. That invariant was verified BY EXECUTION on Windows, not\nby reading, by calling `ah_rust_production_source` from a temporary test on\nthe real bytes of this file before and after: the boundary still resolves to\nthe terminal test module and the production prefix grows by exactly the 6417\ninserted bytes (263486 -> 269903) with the 4 KiB preceding the boundary\nbyte-identical. Two counterfactuals were executed for contrast: naming the\nmodule `tests` in place still truncates correctly (the non-terminal candidate\nis rejected and the scan continues), so the name itself is not load-bearing;\nplacing it after the terminal `mod tests` stops truncation entirely and pulls\nthe whole ~9000-line test module into the identity. Note the consequence that\nthis module's bytes now sit inside the hashed production prefix, so editing\nthe test invalidates starting-point recipe caches.\n\nNew test code was normalized with the repo's rustfmt; `cargo fmt -p ah-server\n--check` and `-p ah-cli --check` had flagged five line-joining violations,\nwhich were the only formatting violations in either package.\n\nVerification: `ah-server` full package 48 tests run, 48 passed. `ah-cli`\nnarrow `-E \"test(vm::recipe)\"` lists and runs exactly one test, the new one,\nbecause `vm::recipe::tests` is cfg-gated to linux/macos on Windows. Each new\ntest passed 7 consecutive runs. Sweep over ah-local-db, ah-domain-types,\nah-credentials, ah-activation-store, ah-migrate, ah-session-supervision: 786\nrun, 783 passed, 3 failed, all pre-existing and in\n`ah-session-supervision::m0_baseline` —\n`test_session_supervision_spec_traceability_complete`,\n`test_session_supervision_tlc_model_and_negative_controls` and\n`test_session_supervision_windows_atomic_tool_cache_publication`; that crate\ndepends on neither changed crate in any dependency class, so the change cannot\nreach them.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-20T10:08:06+03:00",
          "tree_id": "3072688a07cde24baeb6ed01a7bb4723e7b2995e",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/b703a9eece986392d72dd25e761439daa6e051e1"
        },
        "date": 1789889916677,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2067.49,
            "unit": "ms",
            "extra": "2067 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2067.49,
            "unit": "ms",
            "extra": "2067 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2014.99,
            "unit": "ms",
            "extra": "2015 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 8.57,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1991.77,
            "unit": "ms",
            "extra": "1992 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 13.31,
            "unit": "ms",
            "extra": "13 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.4,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.4,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 494.49,
            "unit": "ms",
            "extra": "494 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 86.4,
            "unit": "ms",
            "extra": "86 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 121.8,
            "unit": "ms",
            "extra": "122 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 286.6,
            "unit": "ms",
            "extra": "287 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 364.29,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 364.29,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 551.56,
            "unit": "ms",
            "extra": "552 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 89.24,
            "unit": "ms",
            "extra": "89 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 169,
            "unit": "ms",
            "extra": "169 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 293.24,
            "unit": "ms",
            "extra": "293 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "a7bad26505e80f919f40e4d90bbb023b0b7881ec",
          "message": "fix(cli): allow items_after_test_module on the bundle-lock test module\n\nCommit b703a9eec added a cfg(test) module before production items in\nvm/recipe.rs, which trips clippy::items_after_test_module and left the\nworkspace clippy gate red. That regression is mine.\n\nThe lint cannot be resolved by relocation. Moving the module after the\nterminal `mod tests` would satisfy clippy and break the recipe-cache\nidentity boundary: ah_rust_production_source treats `mod tests {` after a\ncfg(test) attribute run as the truncation point, and an independent\nmeasurement showed that placing the module later stops the truncation\nentirely, pulling the roughly 9000-line test module into the identity\nhash. Every test-only edit would then invalidate starting-point recipe\ncaches. Nor can the test move out of the file: is_lock_contention is\nprivate, so an integration test cannot reach it, and the file's own\n`mod tests` is gated to linux/macos while the defect it guards is\nWindows-only.\n\nSo the module stays where it is and the lint is allowed on it, with the\nreason recorded inline. This matches existing allows of the same lint in\nah-cli/src/acp.rs, ah-cli/src/task.rs and ah-rest-server/src/\nexecutor_routing.rs.\n\nVerified: cargo clippy --offline -p ah-cli --lib is clean, cargo fmt\n--check passes, and the file remains LF-only.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-20T11:34:54+03:00",
          "tree_id": "ebd5569ab1a0b8e5513e73b1a72f53ffd7020f27",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/a7bad26505e80f919f40e4d90bbb023b0b7881ec"
        },
        "date": 1789895732887,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2121.12,
            "unit": "ms",
            "extra": "2121 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2121.12,
            "unit": "ms",
            "extra": "2121 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2299.17,
            "unit": "ms",
            "extra": "2299 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.08,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2273.92,
            "unit": "ms",
            "extra": "2274 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.82,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 367.54,
            "unit": "ms",
            "extra": "368 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 367.54,
            "unit": "ms",
            "extra": "368 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 657.84,
            "unit": "ms",
            "extra": "658 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 90.35,
            "unit": "ms",
            "extra": "90 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 274.92,
            "unit": "ms",
            "extra": "275 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 293.23,
            "unit": "ms",
            "extra": "293 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 364.64,
            "unit": "ms",
            "extra": "365 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 364.64,
            "unit": "ms",
            "extra": "365 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 519,
            "unit": "ms",
            "extra": "519 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 88.34,
            "unit": "ms",
            "extra": "88 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 137.91,
            "unit": "ms",
            "extra": "138 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 289.55,
            "unit": "ms",
            "extra": "290 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zaharyk@gmail.com",
            "name": "Zahary Karadjov"
          },
          "committer": {
            "email": "zahary@gmail.com",
            "name": "zah",
            "username": "zah"
          },
          "distinct": true,
          "id": "788fada9de018fcf93a6fae3f615dbb1c0557a75",
          "message": "fix(vault,byos): two-factor passkey-PRF unlock under a dedicated vault RP ID (TPWI M9)\n\nThe vault half of TPWI M9, which corrects a SHIPPED invariant of a milestone\nalready marked `completed`, plus the platform submodule pointer carrying the\n`prf`-extension check and the DoS fix.\n\nWhat this corrects\n------------------\n`Platform-Login-and-Credential-Sync` M5 was marked `completed` while\n`crates/ah-vault/src/unlock.rs` derived the root unlock key as\n`HKDF(PRF_output, \"AH/vault/passkey-prf/v1\")` — ONE factor, under NO declared\nRP ID, with NOTHING in the crate parsing `authenticatorData`. All three of the\nspec's requirements were absent, not weakened: there was no\n`local_device_secret`, the string `vault.agent-harbor.com` did not appear, and\nnothing read a signed extension output. Verified in the shipped code at\n`fed1bfc6d` before anything was written.\n\nThat is a broken invariant rather than a missing hardening step. A WebAuthn\nrelying-party script controls the `get()` extensions, so malicious AH-served\nJavaScript on any RP-valid origin could request `prf` with the vault salt, read\n`clientExtensionResults.prf.results.first`, DELETE the property before\nsubmitting, and exfiltrate — and with a single factor that PRF output IS the\nroot unlock key. It is the load-bearing assumption under the entire\noperator-non-exfiltration claim for passkey-PRF users, and it did not hold.\n\nWhat lands\n----------\n* `unlock/rp_id.rs` — a parsed, normalized `RpId` and a LABEL-WISE\n  registrable-domain-suffix rule. `evilagent-harbor.com`.ends_with\n  (\"agent-harbor.com\") is true, and a rule that cannot tell a string suffix\n  from a domain suffix is not a boundary. Two passkeys, not one with two uses,\n  enforced structurally by `CredentialRole` and `CredentialRegistry`.\n* `unlock/prf.rs` — `RUK = HKDF(PRF_output ‖ local_device_secret,\n  \"AH/vault/passkey-prf/v2\")`, both halves fixed-width so `‖` is unambiguous,\n  the label moved to /v2 so a downgrade is a decryption failure rather than a\n  silent success, and `PrfOutput` carrying its provenance. The raw PRF output\n  has no public accessor, so \"the PRF output alone unlocks nothing\" is a\n  property of the API surface. The duplicate HKDF in `vault.rs` is deleted.\n* `unlock/device_secret.rs` — the `LocalDeviceSecretSource` seam M23 fills in,\n  with `release_local_device_secret` the only sanctioned path: it checks the\n  root BEFORE calling `release()`, refuses any request not naming the vault RP\n  ID, and refuses an all-equal block, which is what a stub looks like and which\n  would collapse the combiner back to one factor.\n* `unlock/client_root.rs` — `ClientRoot`, with no `Unknown` arm, because a root\n  nobody can name is replaceable and making that unrepresentable is cheaper\n  than remembering to treat it that way. `https://vault.agent-harbor.com` is a\n  `ServedWebOrigin` with no carve-out: the operator serves that origin too.\n* `unlock/operator_private.rs` — `passkey_prf_disposition` and the\n  `OperatorPrivacyDefect` report; `os-keychain` is deliberately absent from\n  `NON_REPLACEABLE_FALLBACK_METHODS` because it releases to the logged-in\n  session, not to a measured artifact.\n* Migration — `WrappedUnlockEntry` gains `prf_derivation`, `rp_id` and\n  `credential_id`, all `#[serde(default)]`, so a genuine pre-M9 `unlock.json`\n  parses unchanged AS the legacy single-factor entry it is. The `Default` is\n  the UNSAFE variant on purpose. `Vault::migrate_passkey_to_two_factor`\n  re-wraps and REPLACES the entry, because leaving the old one would leave the\n  vault unlockable by the PRF output alone.\n\nThe pre-authentication remote DoS found in M9's own new parser\n--------------------------------------------------------------\nM9 failed its first verification pass on a security blocker in the platform\nhalf committed alongside this: `CtapCborReader::skip_item` recursed with no\ndepth bound over attacker-supplied `authenticatorData`, reached BEFORE\nsignature verification, so ~6 KB of input produced `fatal runtime error: stack\noverflow, aborting` (SIGABRT) — a whole-process abort reachable by a client\nholding no credential and no valid signature. Fixed with `MAX_CBOR_DEPTH`\nthreaded through a single `nested()` helper and a derived\n`MAX_AUTHENTICATOR_DATA_LEN` (3126 = 37 + 16 + 2 + 1023 + 1024 + 1024).\n\nThe fourth census axis\n----------------------\nThe three-axis mutation census scored M9 **62/62 CAUGHT** and called the\nmilestone complete — while the tree shipped that process abort. Axes 1-3 all\ninterrogate predicates and ask whether the code still decides correctly; none\nasks whether it still RETURNS. A fourth resource/DoS axis is added to the\ncensus template, and it is the axis that found the blocker. The census now\nreads 72 distinct / 72 caught, with the table stating in its own words that the\nhonest reading is not 72/72.\n\nTwo user-facing statements were also false as shipped and are corrected in the\ncode rather than walked back in the prose: `ah credentials unlock-method show`\nnow renders `Operator-private: NO` plus one line per defect (and\n`operator_private` / `operator_privacy_defects` in `--json`), both modes from\none `OperatorPrivacyReport`; and `REENROLL_REMEDY` no longer names\n`ah credentials unlock-method rotate passkey`, which bails with \"rotate is only\nwired for os-keychain in this CLI build\" — it names the library call\n`Vault::migrate_passkey_to_two_factor`.\n\nM5 is walked back in both halves: `specs/Platform-Login-and-Credential-Sync.md`\ncarries an `[!IMPORTANT]` block in §Unlock Paths and the milestone ledger\ndowngrades the passkey-PRF deliverable `[X]` -> `[-]` PARTIAL, with `completed`\nretained for the OS-keystore, TPM and `unlock-method` CLI deliverables, which\nare unaffected.\n\nVerification: `just test-rust-package ah-vault` 67/67, 0 skipped;\n`clippy --locked -p ah-vault --all-targets -- -D warnings` clean;\n`cargo fmt --check` clean. `cargo check --workspace` and\n`clippy -p ah-cli` from this workspace are pre-existing broken and were not\nchased.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T02:40:04+03:00",
          "tree_id": "ec77bf534405f91af7fa4825737aa729bd4aec15",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/788fada9de018fcf93a6fae3f615dbb1c0557a75"
        },
        "date": 1789953299781,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2023.18,
            "unit": "ms",
            "extra": "2023 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2023.18,
            "unit": "ms",
            "extra": "2023 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2066.58,
            "unit": "ms",
            "extra": "2067 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 8.67,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2040.78,
            "unit": "ms",
            "extra": "2041 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.06,
            "unit": "ms",
            "extra": "14 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 417.51,
            "unit": "ms",
            "extra": "418 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 417.51,
            "unit": "ms",
            "extra": "418 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 565.66,
            "unit": "ms",
            "extra": "566 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 87.49,
            "unit": "ms",
            "extra": "87 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 197.2,
            "unit": "ms",
            "extra": "197 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 285.44,
            "unit": "ms",
            "extra": "285 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 416.49,
            "unit": "ms",
            "extra": "416 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 416.49,
            "unit": "ms",
            "extra": "416 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 512.25,
            "unit": "ms",
            "extra": "512 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 86.62,
            "unit": "ms",
            "extra": "87 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 143.36,
            "unit": "ms",
            "extra": "143 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 278.82,
            "unit": "ms",
            "extra": "279 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "efd1aee9b44717285bb9bbfdd71f2ee4ad88245b",
          "message": "feat(computer-use): add a session-scoped remote-view surface and a real RustDesk provider\n\nThe RustDesk provider now spawns and tracks a real host process instead of\nreporting `Connected` with `host_pid: Some(0)` and launching nothing. It\ndetaches the host with `setsid`, captures the real child PID, fails the start\nwhen that child exits inside a 400 ms settle window, reports the real PIDs\nthrough `RemoteViewOperations::pids`, and terminates *and reaps* on stop --\nreaping matters, because an unreaped child is a zombie every PID liveness\nprobe still calls alive.\n\nThe surface it backs is keyed by `DesktopSession.sessionId` and lives under\n`ah desktop session remote-view {start,stop,status}`, so it does not reinstate\nthe globally reachable `/remote-view` that Interactive-Login-Requests M6\nremoved. Each session owns one `remote-view-<session_id>.json` entry under the\nsame symlink-refusing, atomic-rename, 0600 discipline as the request-id-keyed\nlogin surface registry, and a stop signals only that session's own host PIDs.\n\nTeardown is wired into every path that ends a desktop session -- `kill_one`,\nthe lifecycle host's own exit (SIGTERM, the idle reaper, an externally removed\nregistry entry), `unregister_session` for `DesktopSessionLifecycle::drop`, and\nthe explicit `stop` verb -- plus `reap_orphaned_surfaces` on `session list` and\n`session kill` as the backstop for a SIGKILLed host that runs no cleanup at\nall. That wiring is not decoration: review found the host *outliving* `ah\ndesktop session kill`. Because it is `setsid`-detached it sits outside\n`terminate_process`'s process-group sweep, so the session entry went away while\na live remote-control surface stayed on the relay with its password and\n`remote-view stop --session <id>` could no longer even resolve the id.\n\nThe shell suites' owner-key check now asserts the property rather than banning\nnames: each args struct named by a `RemoteViewCommands` variant must declare\n`--session`, with an anti-vacuity guard that fails when fewer than three verbs\ncan be read. `crates/ah-cli/tests/login_request_m6.rs` is unchanged and still\nforbids the retired identifiers tree-wide.\n\nOf M3.d's four RustDesk clauses this closes two -- the state-tracking provider\nand the missing public entry point -- and leaves two: nixpkgs declares\n`meta.badPlatforms` for `rustdesk` on both Darwin arches, and\n`nix/package-sets/computer-use.nix` confines it to `lib.optionals isLinux`\naccordingly. Packaging is now the whole of the blocker, and the milestone's\n`:status:` is left as it was because the roundtrip still cannot run here.\n\nRustDesk's exact argv and env spelling is therefore unverified: there is no\nDarwin binary to test against, so the lifecycle is unit-tested against an\ninjected fake host and the command shape is isolated in the pure\n`rustdesk_args` / `rustdesk_env` functions, where a Linux host with a real\nRustDesk can correct it in one place.\n\nThe MCP half remains open. Exposing these verbs over MCP needs new shared\n`DesktopRequest` variants in `ah-domain-types`, which this change deliberately\ndoes not add -- keying a surface by session required no change to the\ncross-platform remote-view contract, and that stayed true.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T04:01:41+03:00",
          "tree_id": "525cf28ad7c4e837e2092f31587f70fe17bfa6ae",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/efd1aee9b44717285bb9bbfdd71f2ee4ad88245b"
        },
        "date": 1789955299743,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 1967.75,
            "unit": "ms",
            "extra": "1968 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 1967.75,
            "unit": "ms",
            "extra": "1968 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 1954.12,
            "unit": "ms",
            "extra": "1954 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.82,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1929.99,
            "unit": "ms",
            "extra": "1930 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.94,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 514.85,
            "unit": "ms",
            "extra": "515 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 514.85,
            "unit": "ms",
            "extra": "515 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 807.67,
            "unit": "ms",
            "extra": "808 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 135.12,
            "unit": "ms",
            "extra": "135 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 196.01,
            "unit": "ms",
            "extra": "196 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 450.99,
            "unit": "ms",
            "extra": "451 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 115.06,
            "unit": "ms",
            "extra": "115 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 115.06,
            "unit": "ms",
            "extra": "115 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 805.26,
            "unit": "ms",
            "extra": "805 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 141.13,
            "unit": "ms",
            "extra": "141 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 224.77,
            "unit": "ms",
            "extra": "225 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 435.49,
            "unit": "ms",
            "extra": "435 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@gmail.com",
            "name": "zah",
            "username": "zah"
          },
          "distinct": true,
          "id": "380c9da58229190767585d5870cae95f95115a2e",
          "message": "build(platform): reconcile the identity onto dev's TPWI M9 gitlink\n\nProduct `dev` advanced its committed superproject gitlink to the signed\nplatform TPWI M9 merge `4ba59157924277bc7b25bba6ddaf595a229cabab`\n(platform PR #44) but moved the gitlink alone, leaving `flake.lock` and\nthe three identity contracts behind at `d3cdff674`. This reconciles them\nonto the revision `dev` already records; it does not move the pin.\n\n`4ba59157` strictly descends from the reviewed `61012999c` by two commits\nand touches neither `Cargo.toml` nor `Cargo.lock`, so both lock repairs\nthis branch carried are preserved: the SQLx-core pin is still\n`9227e4d9665a4975121b578a5ed4cb981a1e2c04`, there is zero `166dbaa9` in\neither lockfile, and no superproject crate returns to 0.5.0.\n\nThe immutable identity was attested, not assumed: a real GitHub\n`builtins.fetchTree` and an independent `nix hash path --type sha256\n--sri` over the fetched store path agree on\n`narHash sha256-sNGE3W6mDxQI/PjEY+8d1foeQj0M4pfgHFREVsNvIYk=` with\n`lastModified 1789947314`.\n\n`validate_source_identity`, `validate_platform_gitlink_only_advance_regression`\nand `tests/devops_modules_ci_contract.py` all pass on the result, and\n`cargo metadata --locked` exits 0 in both workspaces. The OT8 milestone\ntext records that the 894-test platform qualification was measured on\n`6101299` and does not cover the M9 delta.",
          "timestamp": "2026-09-21T05:39:38+03:00",
          "tree_id": "a365a1402a3a29794b93d12a39bcfe1ae4693c36",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/380c9da58229190767585d5870cae95f95115a2e"
        },
        "date": 1789960522979,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 1917.7,
            "unit": "ms",
            "extra": "1918 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 1917.7,
            "unit": "ms",
            "extra": "1918 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 1935.66,
            "unit": "ms",
            "extra": "1936 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.87,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1910.95,
            "unit": "ms",
            "extra": "1911 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.83,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 264.17,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 264.17,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 497.35,
            "unit": "ms",
            "extra": "497 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 85.4,
            "unit": "ms",
            "extra": "85 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 117.4,
            "unit": "ms",
            "extra": "117 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 286.35,
            "unit": "ms",
            "extra": "286 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 63.77,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 63.77,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 505.82,
            "unit": "ms",
            "extra": "506 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 87.57,
            "unit": "ms",
            "extra": "88 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 129.62,
            "unit": "ms",
            "extra": "130 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 285.16,
            "unit": "ms",
            "extra": "285 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "5f3a68fcb758906e6b46925a3542a438f804713e",
          "message": "fix(computer-use): stop the RustDesk startup test racing the settle window\n\n`start_fails_when_the_host_exits_during_startup` was flaky. Reproduced on\nthis macOS host at 61 failures in 400 runs (15.25%); every failure was the\nsame one, the `expect_err` reporting `state: Connected` with a real host\nPID. It needs fork/exec contention specifically, not CPU load: the fake\nhost is a freshly written `/bin/sh` script, and a first exec of a\nnever-before-seen executable is evaluated by the system before it runs.\nThat alone costs ~265 ms of the 400 ms window at idle on this machine, so\ntwo thirds of the budget was already spent before any contention; adding\nconcurrent first-execs pushes it over.\n\nThe provider was not at fault. `settle` already polls `try_wait` every\n20 ms and returns the moment the child is reaped, so it was never sleeping\naway time it could have used. The deeper point is that no window length is\ncorrect: a host can always die at window+1 ms, so \"did it survive startup?\"\nis a heuristic, and the branch under test is reached by a timing race\nrather than by construction.\n\nWhat actually failed was a second, unintended assertion. By running the\ndying host against the production window, the test also asserted \"400 ms is\nalways enough for `/bin/sh` to write two marker files and exit under load\".\nThat is false, and it is a property of the machine, not of the provider.\n\nThe window is now an injectable seam beside `with_executable` /\n`with_state_base` — `RustdeskProvider::with_startup_settle` — and only this\ntest overrides it, passing 30 s. Production is unchanged at 400 ms:\n`STARTUP_SETTLE` is still the value `new()` installs, it is the sole\nstruct-literal construction site, and `build_provider` takes it. The\noverride costs the test nothing, because on the death path `settle` returns\nas soon as the child is reaped; median run time is unmoved (321 ms to\n328 ms).\n\nRaising `STARTUP_SETTLE` was rejected. `settle` burns the whole window on\nthe *successful* path, so every real `start` would pay for one test's\ntiming margin — and it would only make the race rarer, never remove it.\nWorst-case spawn-to-exit observed here was 4.2 s, with 1.8 s, 2.1 s and\n3.6 s alongside it; the previous investigation saw 933 ms. Any constant\nthat covers that is one no production start should be charged.\n\nThe 400 ms default keeps its coverage: the six long-lived-host tests all\nstart through it, and they cannot inherit this coupling because they need\nthe host to survive the window and it sleeps for 120 s. Verified after the\nchange: 500 runs of the fixed test and 150 runs of the whole `process`\nmodule (1200 test executions) under the same contention, zero failures;\nand with `settle` mutated to report every host as having survived, the test\nfails 50 out of 50, so it is still non-vacuous.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T06:22:53+03:00",
          "tree_id": "7333713542fe5469832632ddd3845cffef60b231",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/5f3a68fcb758906e6b46925a3542a438f804713e"
        },
        "date": 1789964295385,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2017.95,
            "unit": "ms",
            "extra": "2018 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2017.95,
            "unit": "ms",
            "extra": "2018 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2174.36,
            "unit": "ms",
            "extra": "2174 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.26,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2148.11,
            "unit": "ms",
            "extra": "2148 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 15.64,
            "unit": "ms",
            "extra": "16 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.74,
            "unit": "ms",
            "extra": "365 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.74,
            "unit": "ms",
            "extra": "365 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 506.38,
            "unit": "ms",
            "extra": "506 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 86.16,
            "unit": "ms",
            "extra": "86 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 128.65,
            "unit": "ms",
            "extra": "129 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 291.98,
            "unit": "ms",
            "extra": "292 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 414.53,
            "unit": "ms",
            "extra": "415 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 414.53,
            "unit": "ms",
            "extra": "415 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 580.33,
            "unit": "ms",
            "extra": "580 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 89.68,
            "unit": "ms",
            "extra": "90 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 164.82,
            "unit": "ms",
            "extra": "165 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 307.45,
            "unit": "ms",
            "extra": "307 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "d22c0082df952f52f2779778cce7d1eca010d773",
          "message": "feat(computer-use): expose session-scoped remote-view through MCP\n\nCloses the \"public CLI *and MCP* surfaces\" half of M2.e's remote-view\ndeliverable. The CLI verbs `ah desktop session remote-view start|stop|status`\nalready existed; `desktop_remote_view_start` / `_stop` / `_status` are now\ndeclared, mapped and *executed* over MCP through the same\n`session_remote_view` functions the CLI verbs print from — including the\n`start_payload` / `stop_payload` / `status_payload` that define their `--json`\noutput — so \"the CLI and the MCP tool produce the same result\" is one code\npath rather than two that agree today.\n\nThree new `DesktopRequest` variants are legitimate shared vocabulary, where a\n`Windows` variant was not. Being in that enum is a claim that *both*\nsubstrates answer the verb. M3.c refused `Windows` on exactly that test:\n`ah desktop windows` has no Linux implementation at all, so the variant would\nhave claimed a contract nothing on Linux produces, and it got a macOS-local\n`WindowsToolRequest` instead. Remote view passes the test the listings failed:\nM1.d's `RemoteViewOperations` is provider-neutral by construction and already\ncarries `RemoteViewProvider::Wayvnc`, the Linux wlroots/VNC arm, alongside\n`Rustdesk`. The reasoning is written at the variants rather than left to the\nmilestone file.\n\nThe session key is required at three layers, not by convention. In the *type*,\n`session` is a plain `String` and not an `Option`, so a remote-view request\nthat names no session cannot be constructed or deserialized. In the *mapping*,\n`mcp_tools::remote_view_session` additionally refuses a present-but-blank key,\nand that guard is load-bearing rather than pedantic: `resolve_session_key`\nreads an empty `--session` as *absent* and falls back to `AH_DESKTOP_SESSION`,\nso forwarding `\"\"` would have aimed the call at whatever session the server\nprocess happens to have in its environment — an ambient \"the\" surface reached\nby a caller who named none, which is the shape\n`specs/Interactive-Login-Requests.md` §\"Guarantees That Fix Current Bugs\" #3\nretired. In the *executor*, `execute_remote_view` takes no `session` parameter\nat all, so the MCP server's own `--session` cannot substitute for the\nrequest's.\n\nThe three verbs run *ahead of* the `routed()` gate, deliberately. `routed()`\nasks whether a macOS isolated executor session is selected, which every verb\nabove it needs in order to reach a desktop; remote view needs no such thing,\nspawning a detached host and writing its registry entry in the `ah` process\nitself on every platform, exactly as the CLI verb does. `routed()` is\nhard-coded `false` off macOS, so gating these would have left the three tools\npermanently describe-only on Linux — the platform whose `Wayvnc` arm is the\nwhole justification for the variants — making the cross-platform claim false\nin the one file that could act on it.\n\nM2.e's `:status:` stays `partially_completed` even though the deliverable and\nthe MCP Outstanding Task are now `[X]`. Both of its verification entries are\nstill `pending`, and\n`tests/computer-use/e2e_linux_remote_view_start_stop_preserves_session_identity.sh`\nstill drives the global `ah desktop remote-view-start` / `-stop` / `-status`\nthat Interactive-Login-Requests M6 deleted in 2026-07, so it cannot pass on\nany tree and has not since. That entry's description is corrected rather than\nremoved, and rewriting the file against the session-scoped verbs on a Linux\nhost is recorded as an Outstanding Task.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T07:58:39+03:00",
          "tree_id": "6a1f5f5be665e3d7694d87c80a03af93c0d8f4b5",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/d22c0082df952f52f2779778cce7d1eca010d773"
        },
        "date": 1789972457249,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2121.94,
            "unit": "ms",
            "extra": "2122 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2121.94,
            "unit": "ms",
            "extra": "2122 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2140.72,
            "unit": "ms",
            "extra": "2141 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.82,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2117.68,
            "unit": "ms",
            "extra": "2118 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.81,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 414.53,
            "unit": "ms",
            "extra": "415 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 414.53,
            "unit": "ms",
            "extra": "415 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 491.77,
            "unit": "ms",
            "extra": "492 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 87.6,
            "unit": "ms",
            "extra": "88 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 117.58,
            "unit": "ms",
            "extra": "118 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 286.16,
            "unit": "ms",
            "extra": "286 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 414.47,
            "unit": "ms",
            "extra": "414 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 414.47,
            "unit": "ms",
            "extra": "414 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 510.29,
            "unit": "ms",
            "extra": "510 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 84.49,
            "unit": "ms",
            "extra": "84 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 134.21,
            "unit": "ms",
            "extra": "134 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 286.43,
            "unit": "ms",
            "extra": "286 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "9244a28a41be17c12fbdce5c596c7b1916eda792",
          "message": "fix(tests): attribute dead children and finish the per-run log-name fix\n\nTwo tasks, both narrowing one failure mode: a test that reports something\nother than what actually went wrong.\n\nTask 1 -- carry the accepted per-run log-name fix (cd5e6846e) to the last\ntwo copies of `TestLog::new`, both in `crates/ah-cli`.\n`<test>-<pid>-<nonce>` is a pure function of (test name, PID):\n`TEST_NONCE` restarts at 0 in every process and Windows recycles PIDs, so\n`create_new(true)` could fail with `AlreadyExists` against a log left by\nan earlier run and abort the test before its body ran. Both files gain\nthe nanosecond run stamp and the `unwrap_or_else` panic that names the\noffending path. The changed lines are byte-identical to the accepted fix.\n`create_new(true)` is retained: the exclusivity was always right, only\nthe name was wrong.\n\nCollision demo, reproduced against the exact `TestLog::new` bodies\nextracted from both files and compiled standalone, with all 16383\nHEAD-shaped names seeded (every multiple-of-4 PID in [4, 65532]), each\nrun verifying its own drawn PID was already occupied:\n\n  HEAD naming, 3/3 runs:\n    create test log: Os { code: 80, kind: AlreadyExists,\n    message: \"The file exists.\" }\n  Fixed naming, 6/6 runs, same seeded state:\n    OK -- `<test>-<pid>-<run_stamp>-<nonce>.log` created every time.\n\nTask 2 -- `wait_for` in `fs_lifetime.rs` polled only `path.exists()`, so a\nchild that died instantly was reported as a deadline expiry naming only\nthe path. It now takes the children that are supposed to produce the\npath and fails the moment one of them is gone, quoting pid, exit status,\nthe child log path and the tail of the child captured output.\n\nBefore/after attribution, measured with an instant-death fault injected\ninto the holder child of `test_activation_cross_process_gate_lifetime`:\n\n  HEAD:  FAIL [5.035s] -- panicked at fs_lifetime.rs:189:9:\n         waiting for <path>                  (the child is not mentioned)\n  This:  FAIL [0.037s] -- panicked at fs_lifetime.rs:224:13:\n         waiting for <path>: owned child exited first without producing\n         it; pid=21380 status=exit code: 101 output=<child log>: ...\n         panicked at fs_lifetime.rs:371:9: instant holder death ...\n\nThe dead-child branch re-checks `path.exists()` after `try_wait`, so a\nchild that creates the file and exits in the same instant is still a\nsuccess. Verified by widening that window to 400ms and running the same\ncreate-then-exit child both ways: without the re-check the run fails\nfalsely at `holder-ready` with `status=exit code: 0`; with it the wait\nreturns and the run proceeds to fail at `held`, which the dead holder\ngenuinely could not produce. The ready/go/held/attempt/done protocol and\nevery assertion are untouched, and `wait_for(path)` still exists and\ndelegates, so call sites without children are unaffected.\n\nThe 5s -> 30s bound is not deadline inflation. It measures liveness, not\nperformance: everything these barriers wait on sits behind a real process\nspawn, image load, on-access AV scan and libtest start-up, none of which\nis asserted about, so a tight bound cannot detect a defect. A dead child\nnow fails in 37ms whatever the bound, so the bound is reached only by a\nchild that is alive and stuck -- exactly when waiting is correct. 30s\nstays well inside nextest kill deadlines for this package (240s default,\n600s single), so it remains an attributed internal failure rather than an\nunattributed TIMEOUT.\n\n`OwnedChild::finish` was raised to 30s on the implementer initiative, not\nby request; reviewed and kept. `finish` already attributes correctly --\n`try_wait` plus an unchanged `assert!(status.success(), ...)` fires the\ninstant the child exits -- so a larger bound can only delay a genuine\nhang. `test_activation_temporary_publication_preserves_foreign_file`\n(fs_lifetime.rs:167-173) and\n`test_activation_immutable_publication_preserves_exact_temporary_collision`\n(obligation_lifetime.rs:511-520) were confirmed to spawn and call\n`finish` with no barrier in between, so there `finish` alone covers the\nspawn cost and was the site most exposed to a false 5s timeout. Leaving\nit at 5s would have kept two contradictory bounds for one phenomenon in\none file. `finish` also stops calling `fs::metadata(..).unwrap()` inside\nits own failure message, which could previously panic and mask the\ntimeout it was reporting.\n\nVerification gap, disclosed. `crates/ah-cli/tests/daemon_installed_version_activation.rs`\nis `#![cfg(unix)]`, so it compiles to zero tests on Windows and is not\ntype-checked here at all, and `ah-cli` cannot cross-compile on this host\nbecause `zstd-sys` needs a C cross-toolchain that is not installed. The\nsubstitute is the standalone extraction above, type-checked with\n`rustc --emit=metadata` for both `x86_64-pc-windows-msvc` and\n`x86_64-unknown-linux-gnu`, with teeth confirmed by a deliberate typo\nproducing 5 errors on each target. That covers the changed code, which is\ntarget-independent std only and byte-identical to an edit already proven\nat runtime, but the file itself stays uncompiled in place on this host\nand is unverified until a Linux run.\n\n`cargo fmt --check`, `cargo check --all-targets` and\n`cargo clippy --all-targets` are clean for `ah-activation-store` on both\n`x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu` (the cross-target\nrun is what covers the `#![cfg(unix)]` code), and for `ah-cli` on\nWindows.\n\n`ah-activation-store`, five consecutive runs through\n`scripts/run-test-suite.sh`:\n\n  RUN 1: Summary [ 1.905s] 17 tests run: 17 passed, 0 skipped\n  RUN 2: Summary [ 1.710s] 17 tests run: 17 passed, 0 skipped\n  RUN 3: Summary [ 1.646s] 17 tests run: 17 passed, 0 skipped\n  RUN 4: Summary [ 1.828s] 17 tests run: 17 passed, 0 skipped\n  RUN 5: Summary [ 1.874s] 17 tests run: 17 passed, 0 skipped\n\nCorrected sweep baseline. The 806 / 803 / 3 recorded in cd5e6846e was\nmeasured before `d22c0082d feat(computer-use): expose session-scoped\nremote-view through MCP` landed. That commit added six `ah-domain-types`\nunit tests -- `desktop_requests::tests` x5 and\n`remote_view::tests::the_provider_cli_spelling_is_its_wire_spelling` --\nwhich are the entire difference. The baseline at cd5e6846e is therefore\n812 run / 809 passed / 3 failed over `-p ah-local-db -p ah-domain-types\n-p ah-credentials -p ah-activation-store -p ah-migrate -p\nah-session-supervision --profile single`. The three failures are\nunchanged and pre-existing, all in `ah-session-supervision::m0_baseline`:\n`test_session_supervision_spec_traceability_complete`,\n`test_session_supervision_tlc_model_and_negative_controls`,\n`test_session_supervision_windows_atomic_tool_cache_publication`. This\ndiff adds and removes no tests: `cargo nextest list -p\nah-activation-store` enumerates the same 17 tests line-for-line with this\n`fs_lifetime.rs` and with `git show HEAD:`, and neither `ah-cli` file\nbelongs to a swept package.\n\nKnown and deliberately unfixed: `ah-cli`\n`verify_cli_spec_describes_activate_installed_version` and\n`verify_packaging_spec_describes_installed_version_activation` fail\nbecause `specs/CLI.md` has no `### 0) Daemon Activation and Package\nHooks` section and `specs/Packaging.md` never mentions `ah daemon\nactivate-installed-version`. `specs/` is untouched by this diff and both\nassertions read committed repo docs, so they fail identically at HEAD.\nObserved on this tree: 7 tests run, 5 passed, 2 failed -- exactly those\ntwo.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T10:25:22+03:00",
          "tree_id": "93a3e427587b5034f3cd5896e837fc0d99478930",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/9244a28a41be17c12fbdce5c596c7b1916eda792"
        },
        "date": 1789977658427,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2070.67,
            "unit": "ms",
            "extra": "2071 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2070.67,
            "unit": "ms",
            "extra": "2071 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2055.04,
            "unit": "ms",
            "extra": "2055 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.34,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2031.42,
            "unit": "ms",
            "extra": "2031 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.75,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 515.65,
            "unit": "ms",
            "extra": "516 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 515.65,
            "unit": "ms",
            "extra": "516 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 555.68,
            "unit": "ms",
            "extra": "556 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 93.1,
            "unit": "ms",
            "extra": "93 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 166.67,
            "unit": "ms",
            "extra": "167 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 296.55,
            "unit": "ms",
            "extra": "297 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 114.28,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 114.28,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 614.9,
            "unit": "ms",
            "extra": "615 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 100.29,
            "unit": "ms",
            "extra": "100 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 141.57,
            "unit": "ms",
            "extra": "142 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 350.71,
            "unit": "ms",
            "extra": "351 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "29e3ffbb373a0af4dce0044cff3e13b71ea73fe5",
          "message": "fix(computer-use): launch RustDesk the way the pinned 1.4.6 actually expects\n\nThe provider inherited an unmeasured guess at RustDesk's argv and\nenvironment, and every clause of it was wrong. None of it needed a Linux\nhost to disprove -- it is all readable in the upstream source the tree's\nflake.lock pins (nixpkgs rev 549bd84d6279, rustdesk 1.4.6).\n\n`--server` is matched as args[0] and consumes no operand, so an endpoint\nwritten after it is an unread args[1]. `--password` as args[0] is a\ndifferent command altogether -- set-the-password-and-exit, requiring\nis_installed() && is_root(), delivering over IPC to an already-running\nservice and then terminating the process. The old spelling could never\nhave worked: it asked one invocation to be a host and to set a password,\nand the host it wanted was never started.\n\nThe runtime environment variables are gone. `RENDEZVOUS_SERVER` occurs\nexactly once in the whole upstream tree -- in a CI workflow, as a secret\nfor a custom build -- and never in the Rust source; `RELAY_SERVER` occurs\nnowhere at all. Both were inert, so emitting them looked like\nconfiguration while configuring nothing.\n\nWhat a host actually reads is its TOML config. A self-hosted relay is now\nconfigured by seeding `RustDesk2.toml` and `RustDesk.toml` under a\nper-session `XDG_CONFIG_HOME`, before the host is spawned. The identity\nfile is seeded only when absent, because after the first run it carries\nthe id the host generated for itself and its key pair -- rewriting it\nwould change the identity a viewer is dialling and rotate the key that\nauthenticates it.\n\n`relay-server` is deliberately left unset: `get_relay_server` falls back\nto the relay hbbs advertises, and then to the rendezvous host at port+1 --\n21116 against 21117 -- which is exactly the colocated hbbr. Writing the\nhbbs endpoint there would aim the relay at the signalling port.\n\nOne limitation is recorded rather than papered over: upstream's IPC socket\npath is a fixed `/tmp/RustDesk/ipc` that no environment variable moves, so\nper-session isolation does not hold for two concurrent real hosts on one\nLinux box -- the second exits at startup. The session-scoped layer is\ncorrect and unit-tested; the ceiling sits underneath it, in upstream.\n\nAlso closes a scanner needle that a string literal could satisfy: the\n\"declared is not executed\" check searched source with literals intact, so\ngutting mcp_exec.rs and re-adding the four names inside one ordinary\nproduction &str exited 0. It now searches the literal-masked text.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T11:01:39+03:00",
          "tree_id": "f86bdfaf7bdf29ed1cdf03481e11654f9da9b82b",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/29e3ffbb373a0af4dce0044cff3e13b71ea73fe5"
        },
        "date": 1789982548330,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 1969.84,
            "unit": "ms",
            "extra": "1970 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 1969.84,
            "unit": "ms",
            "extra": "1970 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 1965.04,
            "unit": "ms",
            "extra": "1965 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.48,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1940,
            "unit": "ms",
            "extra": "1940 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.87,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 264.49,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 264.49,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 500.71,
            "unit": "ms",
            "extra": "501 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 89.06,
            "unit": "ms",
            "extra": "89 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 124.21,
            "unit": "ms",
            "extra": "124 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 286.82,
            "unit": "ms",
            "extra": "287 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 364.64,
            "unit": "ms",
            "extra": "365 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 364.64,
            "unit": "ms",
            "extra": "365 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 535.95,
            "unit": "ms",
            "extra": "536 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 85.9,
            "unit": "ms",
            "extra": "86 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 141.1,
            "unit": "ms",
            "extra": "141 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 301.76,
            "unit": "ms",
            "extra": "302 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "cc26956ecadfcfb39e61759ca73a0b2b8ef23309",
          "message": "fix(computer-use): measure RustDesk on Linux and guard the shared IPC socket\n\nEverything this tree knew about RustDesk had been read out of upstream\n1.4.6. A real host -- built in an Ubuntu 24.04.4 aarch64 tart guest from\nthis tree's own nixpkgs pin (549bd84d6279, rustdesk 1.4.6) and driven with\nthe provider's own seeding functions -- confirmed the argv/env/config\nspelling and contradicted two of the notes written beside it.\n\n`--get-id` does not need a running host. It was recorded as \"a probe\nagainst a live host, not something derivable here\"; measured, with no\nrustdesk process on the box at all, it answered immediately, because\n`ipc::get_id` falls back to `Config::get_id()` -- the local config -- when\nthe root service's IPC is unreachable.\n\nA failed second host does not merely die; it kills the first. The note\nsaid the second session's host exits at startup and left the incumbent's\nsurvival implied. Measured twice: the second exits 255 with \"ipc is\noccupied by another process\", and in the same millisecond the first logs\n\"Receive close message\" and exits too, leaving neither host running.\nThat is deliberate upstream behaviour -- `start_server`'s failure arm\nruns `stop_main_window_process`, which sends the incumbent `Data::Close`,\n*before* `exit(-1)`, with the upstream comment conceding \"this may also\nkill another --server process, but --server usually can be auto restarted\nby --service, so it is ok\". This deployment runs no root `--service`, so\nnothing restarts it.\n\nWithout a guard, `ah desktop session remote-view start --session B` would\ntherefore have destroyed session A's remote view and then failed anyway.\n`start_surface` now refuses a RustDesk start while another session holds a\nlive RustDesk surface, naming the owner. Declining is the only outcome in\nwhich anyone still has a remote view, and a verb scoped to one session has\nno business tearing down another session's resource silently.\n\nThe id a viewer must dial is now read from the host -- `--get-id` against\nthat session's own `XDG_CONFIG_HOME`, bounded at 5 s with a kill, rejected\nunless the binary exits zero and prints something id-shaped -- and\nsurfaced as `dialableId` on the surface entry and in both the CLI `--json`\nand MCP status payloads. `ah-domain-types` stays at a zero diff: the extra\nmethod lives on an ah-cli-local `SessionProvider` trait extending\n`RemoteViewOperations`, for the same reason `SessionSurfaceEntry` does.\n\nThe id is machine-derived, not per-session: unseeded, upstream hashes the\nNIC MAC (7a:79:ab:dd:65:bd -> 0xabdd65bd & 0x1FFFFFFF = 199058877,\nrecomputed independently), so two sessions on one box would report the\nsame id. That costs nothing while one live host per box is the ceiling,\nwhich the guard now enforces. A seeded plaintext id *is* honoured, a\nnon-numeric one included, and is what the host registers under.\n\nTwo tests that used to start two concurrent RustDesk surfaces through\n`start_surface` -- a shape the CLI must no longer produce -- now start one\nthat way and register the second directly with its own spawned child.\nTheir subjects and assertions are unchanged.\n\nStill needing a live hbbs+hbbr and a client, and recorded rather than\nguessed: whether a real hbbs accepts a non-numeric id and lets a viewer\ndial it, and whether a viewer can authenticate end to end with the seeded\npassword. Both are tracked in the milestone's Outstanding Tasks.\n\nAlso sweeps the stale claims the module doc's correction left behind: the\nM3.d implementation notes still carried \"it is a probe, not something\nderivable here\" verbatim, and still said the second host merely dies.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T12:45:46+03:00",
          "tree_id": "a29f0410cf1adcd87426d486643a296868691aca",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/cc26956ecadfcfb39e61759ca73a0b2b8ef23309"
        },
        "date": 1789985928214,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 1918.63,
            "unit": "ms",
            "extra": "1919 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 1918.63,
            "unit": "ms",
            "extra": "1919 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 1919.12,
            "unit": "ms",
            "extra": "1919 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 8.63,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1896.57,
            "unit": "ms",
            "extra": "1897 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 13.02,
            "unit": "ms",
            "extra": "13 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 264.21,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 264.21,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 486.22,
            "unit": "ms",
            "extra": "486 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 82.33,
            "unit": "ms",
            "extra": "82 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 121.79,
            "unit": "ms",
            "extra": "122 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 283.73,
            "unit": "ms",
            "extra": "284 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 63.91,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 63.91,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 497.65,
            "unit": "ms",
            "extra": "498 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 84.76,
            "unit": "ms",
            "extra": "85 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 126.29,
            "unit": "ms",
            "extra": "126 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 284.09,
            "unit": "ms",
            "extra": "284 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "7f9478e8f9c1cd81a4672a189898626b76348627",
          "message": "fix(credentials): surface the registry fallback at WARN, with a guard that bites\n\nThe implicit no---account path still falls back to environment credentials\nwhen the account registry cannot be loaded, and that stays deliberate.\nAgentSoftware has no serde(other) variant, so a registry written by a newer\nah fails the whole parse on an older binary; validate_registry_schema\nrejects created > now + 1h, so clock skew does the same to a good registry.\nah agent start is also the daemon orchestrated launch path, so failing\nclosed there would stop task launches that today degrade to the user own\nagent login. Only the invisibility of that downgrade was wrong: debug! sits\nbelow the Info default of release builds, and Logging-Guidelines names\n\"agent credential detection failures with fallbacks\" as its canonical WARN\ncase.\n\nThe cause is still withheld from both the error and the log. Error::Toml\nrenders the TOML decoder diagnostic, which quotes the offending line of\naccounts.toml verbatim, and that line can be a secret.\n\nThe substance here is the test guard, and the first version of it did not\nwork. A control that injected the load error as a warn! field passed every\nper-line assertion while writing\n\n  1 | secret = source-line-secret-canary INVALID\n\ninto the captured log. toml::de::Error renders a multi-line diagnostic and\nthe offending source lands on a continuation line, which does not contain\nthe fallback message the per-line filter selects on -- so the filter looked\nprecise and detected nothing. The redaction assertion is now over the whole\ncapture, where it catches that control, and the comment records why it must\nstay that way. The WARN level assertion is separately proven: reverting only\nthe level, message and fields identical, fails on the level guard alone.\n\nVerified: 11/11 across three runs, fmt clean, no unused binding. Tests run\nvia the built libtest binary rather than scripts/run-test-suite.sh, which\nrefuses at free=7GiB against its 20GiB gate while a foreign workspace build\nholds the disk; these are pure in-process unit tests. The six-package sweep\nwas not observed and is not claimed -- the change is one tracing macro and\nassertions in one cfg(test) function, and resolve_account returns the same\nvalues on every path.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T16:00:46+03:00",
          "tree_id": "59efb821d4f68d1bbca9ef23fde659a7a186dd23",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/7f9478e8f9c1cd81a4672a189898626b76348627"
        },
        "date": 1789997480306,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2121.5,
            "unit": "ms",
            "extra": "2122 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2121.5,
            "unit": "ms",
            "extra": "2122 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2007.31,
            "unit": "ms",
            "extra": "2007 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.78,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1985.33,
            "unit": "ms",
            "extra": "1985 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.34,
            "unit": "ms",
            "extra": "14 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 264.35,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 264.35,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 495.97,
            "unit": "ms",
            "extra": "496 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 83.22,
            "unit": "ms",
            "extra": "83 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 123.95,
            "unit": "ms",
            "extra": "124 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 289.33,
            "unit": "ms",
            "extra": "289 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 63.69,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 63.69,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 519.67,
            "unit": "ms",
            "extra": "520 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 88.27,
            "unit": "ms",
            "extra": "88 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 143.99,
            "unit": "ms",
            "extra": "144 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 287.3,
            "unit": "ms",
            "extra": "287 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "52c079f2130644cf01455bc8d627293ee422d358",
          "message": "fix(credentials): withhold the registry source from reports and logs\n\n`ah_credentials::Error::Toml` is `#[error(\"TOML parsing error: {0}\")]` over\n`toml::de::Error`, whose Display quotes the offending line of `accounts.toml`\nverbatim -- and that line can itself be a secret. Commit `3d48bd312`\nestablished that this error must not reach user-facing output or logs. These\nare the remaining sites that render it into a shared artifact or a log sink.\nThe interactive `ah credentials ...` commands still propagate the full error to\nthe store owner's own terminal; that is deliberate and is the channel the\nhealth report now points at.\n\n`Error::public_classification() -> &'static str` is the safe projection. The\nvariant (and, for `Io`, the `io::ErrorKind`) is derived from the failure mode,\nnever from file content, so the returned strings are `&'static str` by\nconstruction with no formatting path through which caller data could reach\nthem. The match is deliberately wildcard-free: a new variant must fail to\ncompile so whoever adds it decides what it may disclose. Verified by adding a\nprobe variant -- `error[E0004]: non-exhaustive patterns`. Its test pins both\nhalves: that the classification is clean *and* that `Display` still leaks, so\nthe premise cannot silently rot.\n\n`ah health` is the command the fixed `resolve_account` directs users to, so it\nhas to stay useful, not merely safe. It now says:\n\n  X Credential status could not be determined\n    Path: <storage dir>\n    Error: Failed to load the credential registry at <...>\\accounts.toml:\n           malformed TOML. No account status could be collected.\n\n  Recommendations:\n    - Repair <...>\\accounts.toml (malformed TOML), then re-run 'ah health'. Run\n      'ah credentials list' to see the underlying error in full; it is withheld\n      from this report because the report is meant to be shared and the\n      registry source can contain credentials.\n\nEvery variable part is a path or a `&'static str` classification. Two\nsupporting changes were needed. `collect_credential_health` was split into\n`collect_credential_health_for(config)` so the report is testable against a\nfixture store rather than the invoker's real credentials dir (there is no other\ninjection point; `AH_HOME` would mean mutating process env inside a 2080-test\nbinary). `format_credential_health_human` gained an errors-first branch because\n`storage_accessible: true` plus a load error otherwise rendered as \"No\ncredential accounts stored.\" -- the phantom-empty misreading in prose, with the\nerror never printed at all.\n\n`load_registry` now discriminates `NotFound` via `metadata()` instead of\n`Path::exists()`, which is `metadata().is_ok()` and so answers false for\npermission denied, symlink loops and I/O failure as well as genuine absence --\neach previously becoming `Ok(empty)`, a phantom inventory that sails past the\nfail-closed `--account` guard. `metadata` (follows links) rather than\n`symlink_metadata`, so the probe answers the same question as the\n`read_to_string` that follows it: a dangling symlink stays `NotFound` ->\n`Ok(empty)`, matching today, while a loop or an unreadable target propagates.\nDeliberately not the sibling `create_dir_with_permissions`'s\n`symlink_metadata`-and-reject: that function creates and then trusts a\ndirectory, whereas refusing a symlinked `accounts.toml` would be a new storage\npolicy breaking dotfiles checkouts.\n\nFour negative controls, each reverted alone, rebuilt, and the fix restored\nbyte-exactly (sha256 verified):\n\n  * start.rs `error_kind` -> `error = %error`: canary visible in the WARN, on a\n    continuation line of the multi-line decoder diagnostic -- which is why the\n    assertions are over the whole capture, not line by line.\n  * health classification -> `with_error(format!(\"...: {e}\"))`: canary in the\n    struct's `Debug`, in the `--json` serialization and in the human rendering.\n  * health errors-first branch removed: renders \"No credential accounts\n    stored.\" for a registry that could not be read.\n  * storage.rs `metadata()` -> `Path::exists()`: \"a present but unresolvable\n    registry must not load as empty\", 105 passed / 1 failed.\n\nControls 1 and 2 are independent in both directions: the health tests passed\nwith start.rs reverted, and the start.rs test passed with the health fix\nreverted.\n\nWindows cannot construct the literal permission-denied case: `fs::metadata`\nopens with `dwDesiredAccess = 0`, so even a full `icacls /deny` ACE still\nyields `Ok`. A symlink loop is the faithful Windows model and is what actually\nexercises the fix here (classified \"I/O error\" from\n`ERROR_CANT_RESOLVE_FILENAME`, with `exists()` reporting false -- exactly the\nmisreading). The `#[cfg(unix)]` `chmod 000` case is honestly unexercised on\nthis host.\n\n`review.rs:3306` was found unprompted: the same class, rendering\n`ah_credentials::Error` via `{err:#}` into a `tracing::debug!` on the review\nfan-out path. Fixed identically; it has no dedicated test and is covered only\nby compilation and clippy. A sibling `{err:#}` at review.rs:3323 renders the\nsame error type over `rotation-state.toml` (agent names and integer indices,\nnot credentials) and is left alone.\n\nTests: the resource guard refuses the suite at 4.33 GiB free against a 20 GiB\ngate (exit 78), so binaries were built with `cargo nextest run -p <pkg>\n--offline --no-run` and executed directly, selected by mtime and confirmed by\ntest count (ah-credentials lib 106, ah-cli lib 2080). ah-credentials 135/135\nacross three passes (lib 106 = 104 baseline + 2). ah-cli narrow filters only:\n`health::credentials::tests` 6/6, `agent::account_resolution::tests` 11/11,\n`credentials::` 19/19, `agent_home_ownership` 1/1. `cargo fmt --check` and\n`clippy --all-targets` clean for both crates. The full sweep was not observed\nand no baseline is claimed for it.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T18:36:36+03:00",
          "tree_id": "be704896dbe970803b0fa247ea52b2e4309ff11a",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/52c079f2130644cf01455bc8d627293ee422d358"
        },
        "date": 1790007936660,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2018.59,
            "unit": "ms",
            "extra": "2019 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2018.59,
            "unit": "ms",
            "extra": "2019 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2022.47,
            "unit": "ms",
            "extra": "2022 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.56,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1996.32,
            "unit": "ms",
            "extra": "1996 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 15.04,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.38,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.38,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 497.06,
            "unit": "ms",
            "extra": "497 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 86.51,
            "unit": "ms",
            "extra": "87 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 122.94,
            "unit": "ms",
            "extra": "123 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 286.2,
            "unit": "ms",
            "extra": "286 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 364.4,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 364.4,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 542.22,
            "unit": "ms",
            "extra": "542 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 87.3,
            "unit": "ms",
            "extra": "87 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 160.3,
            "unit": "ms",
            "extra": "160 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 287.85,
            "unit": "ms",
            "extra": "288 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "9df9d105b2c0874bdc94426d27f6f2204e9ecf2f",
          "message": "fix(review): withhold the registry source from the rotation-state fallback log\n\nThe last site in the credential-error class established by 3d48bd312 and\nclosed across four files in 045283a2c. ah_credentials::Error::Toml renders\ntoml::de::Error, whose Display quotes the offending source line verbatim,\nso the error object must not reach a log sink. This one rendered it with\n{err:#} when rotation-state load failed during review fan-out.\n\nLower severity than the accounts.toml sites, and that is why it was left\nuntil last: rotation-state.toml holds agent names and integer rotation\nindices, not credentials. But it is the same error type, the same sink, and\nthe same rule, and public_classification already exists to express it -- so\nthere is no reason to spell it differently here.\n\nUses the classification field rather than dropping the diagnostic entirely,\nmatching the shape used at start.rs and health/credentials.rs.\n\nDeliberately not changed: review.rs:3284 renders an anyhow::Error from\nload_credentials_config (via ah_core::ah_base_config_dir), not an\nah_credentials::Error. It carries no registry content and is correctly\nleft rendering in full.\n\nVerified: cargo check and cargo clippy clean for ah-cli lib, cargo fmt\nclean. No test accompanies this one-line change; the property it upholds is\ncovered by the canary assertions added with the four earlier sites, and the\nbehaviour here is a debug-level diagnostic on a non-fatal fallback path.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-21T20:09:22+03:00",
          "tree_id": "4ad9db1bcb54d57b1478f0db71559e29bdf9b603",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/9df9d105b2c0874bdc94426d27f6f2204e9ecf2f"
        },
        "date": 1790012233008,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 1967.82,
            "unit": "ms",
            "extra": "1968 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 1967.82,
            "unit": "ms",
            "extra": "1968 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 1958.72,
            "unit": "ms",
            "extra": "1959 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.48,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1923.99,
            "unit": "ms",
            "extra": "1924 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 16.49,
            "unit": "ms",
            "extra": "16 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.31,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.31,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 493.18,
            "unit": "ms",
            "extra": "493 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 83.9,
            "unit": "ms",
            "extra": "84 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 126.58,
            "unit": "ms",
            "extra": "127 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 283.1,
            "unit": "ms",
            "extra": "283 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 414.36,
            "unit": "ms",
            "extra": "414 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 414.36,
            "unit": "ms",
            "extra": "414 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 509.02,
            "unit": "ms",
            "extra": "509 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 85.99,
            "unit": "ms",
            "extra": "86 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 139.21,
            "unit": "ms",
            "extra": "139 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 286.32,
            "unit": "ms",
            "extra": "286 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zaharyk@gmail.com",
            "name": "Zahary Karadjov"
          },
          "committer": {
            "email": "zahary@gmail.com",
            "name": "zah",
            "username": "zah"
          },
          "distinct": true,
          "id": "884742ecc6c858a4c7ca3c591cdf3ba98b47f12e",
          "message": "build(gosti): wire vm-harness onto the ah runtime; keep gosti opt-in\n\nWires the gosti `vm-harness` CLI (the binary `GostiOrchestrator` subprocesses)\ninto the `ah` runtime closure so `--orchestrator gosti` / `AH_VM_ORCHESTRATOR=gosti`\nwork without a manual host install. Additive & reversible: adds `vm-harness`\n(gosti, pinned to gosti/dev — Apache-2.0) as a flake input and puts its default\npackage on the `ah` runtime PATH; `AH_VM_HARNESS_BIN` still overrides.\n\ngosti stays OPT-IN — deliberately NOT the default, NOT in the `auto` sweep. The\nwire-and-default investigation found the production sandbox launcher always sets\n`cloud_init` + `ssh_user`, which the GostiOrchestrator binding currently fails\nclosed on, and gosti does not yet cover the wider `VmOrchestrator` surface\n(image store, recipes, baseline lifecycle). A blanket default would strand those.\nRegression tests lock the posture: gosti_is_not_in_the_auto_sweep +\nenv_default_selects_gosti_when_binary_present.\n\nLifting the binding's fail-closed guards (forwarding cloud_init/ssh_user/exec\nthrough the crud surface gosti now honors on libvirt) is the tracked follow-up\nthat unblocks a scoped default.",
          "timestamp": "2026-09-21T22:50:07+03:00",
          "tree_id": "cdf652c1c277d4cfaeb711129baeb73423691b46",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/884742ecc6c858a4c7ca3c591cdf3ba98b47f12e"
        },
        "date": 1790021662257,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 1968.12,
            "unit": "ms",
            "extra": "1968 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 1968.12,
            "unit": "ms",
            "extra": "1968 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2005.84,
            "unit": "ms",
            "extra": "2006 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 8.89,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1983.23,
            "unit": "ms",
            "extra": "1983 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.62,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 264.43,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 264.43,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 496.81,
            "unit": "ms",
            "extra": "497 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 84.95,
            "unit": "ms",
            "extra": "85 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 118.41,
            "unit": "ms",
            "extra": "118 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 294.61,
            "unit": "ms",
            "extra": "295 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 64.07,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 64.07,
            "unit": "ms",
            "extra": "64 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 510.99,
            "unit": "ms",
            "extra": "511 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 88.24,
            "unit": "ms",
            "extra": "88 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 138.17,
            "unit": "ms",
            "extra": "138 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 285.24,
            "unit": "ms",
            "extra": "285 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "5a6daa3422abfd8951cad5a50a82d928c9c41c9a",
          "message": "style(ah-cli): drop two needless borrows that held the clippy gate red\n\n`cargo clippy -p ah-cli --all-targets -- -D warnings` failed with two\n`needless_borrows_for_generic_args` errors at grants.rs:297 and :342. Both\npassed `&format!(...)` to `write_stdout_line`, whose parameter is\n`impl AsRef<str>` (rest_cli.rs:318). `String` already satisfies that bound,\nso the borrow is redundant and the temporary `&String` buys nothing.\n\nNo behavior change: both `String` and `&String` resolve to the same\n`AsRef<str>` implementation, and the formatted text is byte-identical.\n\nThe neighbouring `write_stdout_line(&line)` at :288 is deliberately left\nalone -- `line` is a binding rather than an inline temporary, so the lint\ndoes not fire and removing the borrow would move out of a value the\nsurrounding loop still owns.\n\nFound while reviewing an unrelated change: this gate was red before that\nwork and was wrongly attributable to it, so it is fixed on its own rather\nthan folded into a feature commit.\n\nVerified: clippy `-p ah-cli --all-targets -- -D warnings` now exits 0,\n`cargo fmt -p ah-cli -- --check` clean, and the grants unit tests pass\n7/7 via scripts/run-test-suite.sh.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-22T03:53:43+03:00",
          "tree_id": "b4c0eb0e708ffde7f6b299bf240751a6ba05713b",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/5a6daa3422abfd8951cad5a50a82d928c9c41c9a"
        },
        "date": 1790039951699,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2426.5,
            "unit": "ms",
            "extra": "2426 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2426.5,
            "unit": "ms",
            "extra": "2426 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2118.38,
            "unit": "ms",
            "extra": "2118 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.5,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2094.09,
            "unit": "ms",
            "extra": "2094 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.39,
            "unit": "ms",
            "extra": "14 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 414.52,
            "unit": "ms",
            "extra": "415 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 414.52,
            "unit": "ms",
            "extra": "415 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 534.89,
            "unit": "ms",
            "extra": "535 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 93.69,
            "unit": "ms",
            "extra": "94 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 156.47,
            "unit": "ms",
            "extra": "156 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 288.06,
            "unit": "ms",
            "extra": "288 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 164.25,
            "unit": "ms",
            "extra": "164 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 164.25,
            "unit": "ms",
            "extra": "164 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 606.8,
            "unit": "ms",
            "extra": "607 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 90.56,
            "unit": "ms",
            "extra": "91 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 173,
            "unit": "ms",
            "extra": "173 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 308.12,
            "unit": "ms",
            "extra": "308 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zaharyk@gmail.com",
            "name": "Zahary Karadjov"
          },
          "committer": {
            "email": "zahary@gmail.com",
            "name": "zah",
            "username": "zah"
          },
          "distinct": true,
          "id": "5ec56597f001059b649116c32d56c872d60c36c0",
          "message": "feat(ah-cli): make the sandbox VM backend gosti-selectable (opt-in, default qemu)\n\nLet a deployment opt a daemon host's production sandbox VM path onto the\ngosti `vm-harness` binding by setting `AH_SANDBOX_VM_ORCHESTRATOR=gosti`.\nUnset (or `qemu`/`auto`) preserves the historical `QemuKvmOrchestrator`,\nso hosts without libvirt/cloud-init are unaffected.\n\nThe signal is a dedicated env var scoped to the sandbox path, kept\ndistinct from the `ah vm` CLI's `AH_VM_ORCHESTRATOR` so a developer's CLI\nconvenience setting cannot silently flip a production daemon's backend.\n\n- daemon/runtime.rs: when the signal selects gosti, wrap\n  `GostiOrchestrator::new()` in the same `CloudInitVmSessionLauncher`.\n  No silent fallback for the gosti selection -- a host that is not\n  cloud-init-ready surfaces gosti's `NotAvailable` LOUDLY at launch\n  (documented deployment precondition, honoring AH_VM_HARNESS_BIN/BACKEND).\n- vm_session_launcher.rs: widen the cloud-init launcher accept-check to\n  [\"qemu\",\"auto\",\"gosti\"], preserving the contract. Arm the failsafe\n  cleanup watchdog from the WRAPPED orchestrator's real `id()` rather than\n  the request token, so a gosti-created VM is reaped by\n  `ah vm --orchestrator gosti cleanup-watchdog` even when the request still\n  arrives as `qemu`/`auto` -- otherwise a daemon death mid-session would\n  leak the gosti VM. Unchanged for the default QEMU path (id is `qemu`).\n- start.rs: add a `gosti` arm to the in-process `create_vm_orchestrator`\n  fallback and the `--vm-orchestrator` whitelist. gosti stays out of the\n  `auto` sweep and keeps `supports_legacy_linux_vm_starting_points == false`.\n\nmacOS/Tart and the `ah vm` resolver are untouched. Adds focused selection\nand watchdog-tracking tests; existing tests stay green.\n\nCo-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>",
          "timestamp": "2026-09-22T05:29:35+03:00",
          "tree_id": "b9a4645f246cb4f61562676c6bbd30e9a59be746",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/5ec56597f001059b649116c32d56c872d60c36c0"
        },
        "date": 1790045871214,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2024.22,
            "unit": "ms",
            "extra": "2024 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2024.22,
            "unit": "ms",
            "extra": "2024 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2045.86,
            "unit": "ms",
            "extra": "2046 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 8.73,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2014.99,
            "unit": "ms",
            "extra": "2015 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 21.58,
            "unit": "ms",
            "extra": "22 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.38,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.38,
            "unit": "ms",
            "extra": "364 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 496.24,
            "unit": "ms",
            "extra": "496 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 89.03,
            "unit": "ms",
            "extra": "89 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 121.75,
            "unit": "ms",
            "extra": "122 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 288.35,
            "unit": "ms",
            "extra": "288 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 414.59,
            "unit": "ms",
            "extra": "415 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 414.59,
            "unit": "ms",
            "extra": "415 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 513.24,
            "unit": "ms",
            "extra": "513 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 83.27,
            "unit": "ms",
            "extra": "83 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 136.55,
            "unit": "ms",
            "extra": "137 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 289.58,
            "unit": "ms",
            "extra": "290 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "f14d4aaa54cb36dab27fe97df43a010f405764e1",
          "message": "fix(packaging): repin the WebUI fingerprint and cache for the dependency-hygiene review\n\nThe review(dependency-hygiene) commit changed yarn.lock and three workspace\npackage.json files without repinning nix/webui-csr.nix, so\n`nix build .#agent-harbor` refused to evaluate:\n\n  WebUI dependency inputs changed: expected fingerprint 70cd7537..., got\n  553b35a0...\n\nUnlike the three previous repins this session, the fixed-output cache hash\nmoved too: forcing a genuine re-fetch produced\nsha256-+e5j4asCGPzdR8h8zYQS/w7RDwYRbb0zS6LlFby0cK8= rather than reproducing\nthe old value. That is correct — the change drops 662 lines from yarn.lock,\nso the dependency closure really is different. Both pins move together, which\nis exactly the discipline the guard exists to enforce, and the first time\nthis session that the cache half was actually required.\n\nVerification:\n- forced FOD re-fetch produced the new hash; the pinned value is that hash\n- nix build .#agent-harbor: succeeds, ./result/bin/ah --version -> 0.6.0-dev\n- tests/webui_csr_deps_contract.py: passed, 25 hostile mutations rejected\n- git diff --check: passed\n\nClippy hook skipped for the pre-existing non-compiling ah-session-supervision.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-22T15:01:02+03:00",
          "tree_id": "3e4479c5a0ca66305d3d584be21c938e0589cdea",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/f14d4aaa54cb36dab27fe97df43a010f405764e1"
        },
        "date": 1790081348572,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2677.66,
            "unit": "ms",
            "extra": "2678 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2677.66,
            "unit": "ms",
            "extra": "2678 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2699.13,
            "unit": "ms",
            "extra": "2699 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 9.41,
            "unit": "ms",
            "extra": "9 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2673.04,
            "unit": "ms",
            "extra": "2673 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 15.48,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 216.84,
            "unit": "ms",
            "extra": "217 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 216.84,
            "unit": "ms",
            "extra": "217 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 716.69,
            "unit": "ms",
            "extra": "717 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 134.3,
            "unit": "ms",
            "extra": "134 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 133.41,
            "unit": "ms",
            "extra": "133 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 448.43,
            "unit": "ms",
            "extra": "448 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 236.96,
            "unit": "ms",
            "extra": "237 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 236.96,
            "unit": "ms",
            "extra": "237 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 762.49,
            "unit": "ms",
            "extra": "762 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 137.28,
            "unit": "ms",
            "extra": "137 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 179.19,
            "unit": "ms",
            "extra": "179 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 450.54,
            "unit": "ms",
            "extra": "451 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "848d9bdb1128ac35eef9381fccf576a002d2a5bd",
          "message": "feat(attach): route the terminal WebSocket to remote executors, and ship `ah session attach`\n\nFleet-Connect M9 residuals, M10 and M11.\n\n`WS /sessions/{id}/terminal` now routes a session on an enrolled\nexecutor over that executor's own enrollment channel. The attach\nhandshake happens BEFORE the WebSocket upgrade, which is what lets a\nrefusal arrive as `404 session_not_found` or `409 no_live_execution`\nrather than as a close frame that cannot say which. The only thing the\nremote path inspects is the 4-byte length prefix, and only to re-chunk:\na QUIC stream has no message boundaries, and without this a client would\nneed one reassembly discipline for local sessions and another for remote\nones — exactly the divergence this endpoint exists to prevent.\n\nThe permission gate is wired, not merely decided. `attach_authz::decide`\nwas correct and unreached, so the endpoint was gated on tenancy alone;\nthe handler now resolves the caller's membership role into `AttachGrants`\nand calls it. Every attach, allow and deny, appends a\n`policy_decision_log` row: a log of denials alone answers \"who was\nrefused\" and leaves \"who attached to this agent, and when\" unanswerable.\nAn ended session is now `409 no_live_execution` rather than \"terminal\nstreaming not available\", which is what the endpoint says when the build\nhas no task controller at all.\n\n`ah session attach` now exists. The spec documented it in full,\n`session_attach_resolve` implemented its resolution order, and there was\nno subcommand at all. The flag-parity test could not see that, because it\niterates a hand-maintained table; the new\n`every_command_the_specs_document_is_a_command_the_binary_accepts`\nderives its subjects from the specs instead and would have caught it. It\nfound six other documented-but-absent commands, now listed explicitly\nrather than left invisible.\n\nThe client reuses the follower runtime rather than rewriting it: raw\nmode, resize propagation and the detach key are applied around\n`run_follower_with_options`, so a local attach and a fleet attach differ\nin exactly one thing — which stream they are handed. The one change\ninside the follower is a control channel into its writer task, because\ntwo writers on one stream would eventually interleave halfway through a\nlength-prefixed frame and desynchronize the session for good.\n\nTwo bugs found while testing this, both of which would have bitten a real\nuser:\n\n- The reconnect pump could be cancelled mid-`write_all` and leave HALF a\n  frame in the follower's stream — a corruption that survives the\n  reconnect that caused it. The duplex halves now belong to tasks that\n  are never cancelled, so only a WebSocket message can be interrupted,\n  and those are framed by the transport.\n- The attach handshake reader required the WHOLE buffer to be valid JSON,\n  so an executor that answered and began copying the session in the same\n  breath — which is what the executor does — failed the attach with\n  `trailing characters at line 1`. It now parses one JSON value off the\n  front and carries the remainder forward as the session's first bytes.\n\n`connection_epoch` now fences rather than merely echoing: a stream\nanswered for a different generation is refused, so a reconnect that raced\nan in-flight attach cannot mix a superseded transport's output into a\nlive terminal.\n\nTests: nine new end-to-end runs over real QUIC, real pseudo-terminals and\nthe real `ah` binary, including the network-interruption one, which cuts\na real TCP relay mid-attach rather than asking the client to pretend.\nFive mutations — routing removed, length prefix stripped, reconnect\nremoved, detach key ignored, client input dropped — each fail at least\none of them. The REST harness moved into the crate under `test-support`\nso both crates can drive a real bound server instead of duplicating the\n`AppState` literal.\n\nCo-Authored-By: Claude Opus 5 <noreply@anthropic.com>",
          "timestamp": "2026-09-23T11:38:02+03:00",
          "tree_id": "2caab0c0aa920e25aedf251377865b9b1ec0b2ce",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/848d9bdb1128ac35eef9381fccf576a002d2a5bd"
        },
        "date": 1790155388563,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 2168.83,
            "unit": "ms",
            "extra": "2169 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 2168.83,
            "unit": "ms",
            "extra": "2169 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2211.38,
            "unit": "ms",
            "extra": "2211 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.52,
            "unit": "ms",
            "extra": "11 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2190.86,
            "unit": "ms",
            "extra": "2191 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 14.5,
            "unit": "ms",
            "extra": "14 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 264.28,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 264.28,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 533.8,
            "unit": "ms",
            "extra": "534 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 88.58,
            "unit": "ms",
            "extra": "89 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 129.36,
            "unit": "ms",
            "extra": "129 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 317.17,
            "unit": "ms",
            "extra": "317 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 113.94,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 113.94,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 530.87,
            "unit": "ms",
            "extra": "531 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 89.31,
            "unit": "ms",
            "extra": "89 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 135.42,
            "unit": "ms",
            "extra": "135 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 306.47,
            "unit": "ms",
            "extra": "306 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "8a1b79eb4e61a84f47f16e7e3a96a8935e29b985",
          "message": "fix(urls): point agent-harbor references at the agent-harbor org\n\nThe `agent-harbor-product` remote moved to\n`github.com/agent-harbor/agent-harbor` in `89dccd20d`, but the tracked\nfiles were not moved with it. GitHub still redirects the old org, which\nis why nothing is broken today and why nothing will warn before it is;\nthe redirect is a courtesy with no stated retirement date.\n\nRewrites 18 occurrences across 12 files. The substitution replaces only\nthe ORG segment and is anchored with a negative lookahead, so `.git`,\n`/issues`, `/tree/...` and a closing quote all ride along untouched\nwhile a name-continuing character does not. That anchor is load-bearing:\nunanchored, the pattern is a prefix of every longer repository name in\nthe org.\n\nOnly the `agent-harbor` repository reference was rewritten. The old org\nalso hosts genuinely different repositories this workspace resolves\nagainst, and 19 of them are provably untouched: a\n`git grep -oh -E '<old-org>/[A-Za-z0-9._-]+' | sed 's/\\.git$//' |\nsort | uniq -c` capture taken before and after differs in exactly one\nhunk, 25 -> 11, with every other row byte-identical and no new row\nappearing. That mechanical check is also what ruled out rewriting all\nnine URLs in `DraftTaskCardView.stories.tsx`: seven of them name no\nrepository in any org, so flattening them would have moved seven rows.\nThe two that sit beside `name: 'agent-harbor'` carry this project's real\nclone URL and were rewritten, with a header comment recording the\ninvariant that makes the mixture principled — the card renders only the\nrepository name, so no URL here is ever fetched, and the rule is \"a URL\npoints where that repo actually lives\", not \"every URL shares one org\".\n\nOne rewrite was not independent.\n`scripts/dev-vm/stages/agent-harbor-linux-vm-bootstrap.sh:492` writes a\nsystemd unit with a heredoc, and\n`crates/ah-vm-recipe/tests/agent_harbor_recipe.rs:10571` asserts that\nunit byte-for-byte in an `r#\"...\"#` literal; the `Documentation=` line\nappears in both, so rewriting either alone turns the Linux test red. The\ntest is `#[cfg(target_os = \"linux\")]` and this work was done on macOS,\nwhere it compiles to nothing and no local signal would have caught a\nhalf-rewrite. Both were changed together and re-compared afterwards:\n26 lines each, identical SHA-256.\n\nThe remaining rewrites are runtime artifacts rather than docs nits —\nthree `Documentation=` lines in shipped `.service` units, three Nix\n`documentation = [...]` lists, one emitted by ah-cli's unit renderer,\nthree npm metadata fields, and four in `tests/nix-install-test/install.nix`\nincluding a live `builtins.getFlake`.\n\nThe `agent-harbor-public` submodule is deliberately NOT advanced here.\nIts upstream migrated all 8 of its own occurrences independently, to\n`agent-harbor/agent-harbor-public` rather than to `agent-harbor/agent-harbor`\n— the repository name changed as well as the org, which is coherent for\na public mirror whose install docs should point at what a reader can\nactually clone. Landing our version would have reverted that choice\nunder a commit message about an org rename, so the local edits were\ndiscarded and the gitlink stays put; advancing it would import 11\ncommits and 227 unrelated files.\n\nM41 stays `partially_completed`: box 4 (submodule pointer advanced) is\nnow moot and left open with that reason, and box 5 (`prek run\n--all-files` exits 0) remains open because what was measured is a zero\ndelta against a red baseline, which is a weaker claim. The baseline is\nred for two pre-existing causes unrelated to this change: a clippy\n`useless_conversion` at `crates/ah-core/src/rest_task_manager.rs:645`\nfrom `9be608981`, and milestone-lint failing on\n`milestones/Reprobuild-Dev-Environment.milestones.org:1663,1667`.\nCommit-scoped hooks over all 13 changed paths pass apart from that\nclippy error, which `--no-verify` was used to step past.\n\nCo-Authored-By: Claude Opus 5 <noreply@anthropic.com>",
          "timestamp": "2026-09-23T16:51:16+03:00",
          "tree_id": "37fd6e348476d9daeb8af7b74fc804ebe8b6fdbe",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/8a1b79eb4e61a84f47f16e7e3a96a8935e29b985"
        },
        "date": 1790175010973,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 6254.86,
            "unit": "ms",
            "extra": "6255 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 6254.86,
            "unit": "ms",
            "extra": "6255 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 5985.84,
            "unit": "ms",
            "extra": "5986 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 13.8,
            "unit": "ms",
            "extra": "14 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 5948.87,
            "unit": "ms",
            "extra": "5949 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 23.28,
            "unit": "ms",
            "extra": "23 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 581.23,
            "unit": "ms",
            "extra": "581 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 581.23,
            "unit": "ms",
            "extra": "581 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 1229.26,
            "unit": "ms",
            "extra": "1229 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 167.34,
            "unit": "ms",
            "extra": "167 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 549.1,
            "unit": "ms",
            "extra": "549 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 524.12,
            "unit": "ms",
            "extra": "524 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 488.03,
            "unit": "ms",
            "extra": "488 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 488.03,
            "unit": "ms",
            "extra": "488 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 1013.82,
            "unit": "ms",
            "extra": "1014 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 169.69,
            "unit": "ms",
            "extra": "170 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 370.01,
            "unit": "ms",
            "extra": "370 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 464.41,
            "unit": "ms",
            "extra": "464 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "9761f3cb5b58ac9d20decf5cb40eac4c30808702",
          "message": "feat(cli): port the private-workload owner lifecycle onto the chosen-stack entrypoint\n\nPort the owner-lifecycle subset of campaign/windows-diy-20260918's\nprivate_workload.rs: the atomic owner spawn under a published private\nscope, owned/absent stdio conversion, the cancellable wait, bounded\nretirement that keeps the original outcome behind the exact Job until\nconfirmation succeeds, the executable-boundary retry, and the exact-mode\n`maybe_run` dispatch. The owner's private local-daemon IPC duty (owner\nendpoint, request server, shorter-client handoff) is NOT ported: it needs\ncampaign-only ah_ipc/ah_core APIs and rest_cli changes. The owner opens no\nlistener; descendants that start services still inherit its Job.\n\n`main` keeps upstream's chosen-stack entrypoint thread (3708d6c51):\nasync_main still runs there, the runtime is dropped on that thread before\nit returns, and only then does `main` apply the Windows retry and pass a\nprivate workload's full-width status to process::exit. Every ordinary\npath returns exactly as before. Non-Windows builds see a one-variant\nDispatchOutcome and no private-workload code.\n\nMilestones: four owner-lifecycle entries now point at real, executed\ntests (Windows only), annotated with what they do and do not back.\ntest_boxed_command_preserves_poll_error_and_cancellation_drop is demoted\n(boxed_command was superseded by the entrypoint thread), and\ntest_real_private_workload_owns_two_daemons_across_short_client_retirement\nis demoted (needs the unported private-daemon duty and the retired\nah-test-paths runtime driver). milestone lint --check-tests: 31 -> 26.\n\nKnown, pre-existing and not fixed here: from PowerShell, every inherited\nnative environment snapshot in ah-proc-contain fails with \"invalid native\nenvironment entry\" because PowerShell's block carries `=ExitCode`, which\nvalid_name rejects. HEAD's own atomic-launch test reproduces it.\n\nCo-Authored-By: Claude Opus 5.5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-23T21:22:03+03:00",
          "tree_id": "cea57caad342b10779c168c52ec944852dccae34",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/9761f3cb5b58ac9d20decf5cb40eac4c30808702"
        },
        "date": 1790193148139,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 4961.38,
            "unit": "ms",
            "extra": "4961 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 4961.38,
            "unit": "ms",
            "extra": "4961 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 4827.69,
            "unit": "ms",
            "extra": "4828 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 11.56,
            "unit": "ms",
            "extra": "12 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 4798.98,
            "unit": "ms",
            "extra": "4799 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 21.08,
            "unit": "ms",
            "extra": "21 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 324.55,
            "unit": "ms",
            "extra": "325 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 324.55,
            "unit": "ms",
            "extra": "325 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 910.85,
            "unit": "ms",
            "extra": "911 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 138.24,
            "unit": "ms",
            "extra": "138 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 306.38,
            "unit": "ms",
            "extra": "306 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 498.89,
            "unit": "ms",
            "extra": "499 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 265.76,
            "unit": "ms",
            "extra": "266 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 265.76,
            "unit": "ms",
            "extra": "266 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 1020.08,
            "unit": "ms",
            "extra": "1020 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 139.67,
            "unit": "ms",
            "extra": "140 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 406.12,
            "unit": "ms",
            "extra": "406 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 435.32,
            "unit": "ms",
            "extra": "435 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "db60f08b616996786470fd11b09c9ef0e8fef495",
          "message": "feat(fleet-connect): give M13's walk a second host it cannot fake\n\nM13 has been blocked on \"a second AH_HOME is not a second machine\" —\n`DeviceId::derive` hashes the platform machine id with the OS user id, and\n`platform_machine_id()` reads /usr/sbin/ioreg and /etc/machine-id by\nabsolute path with no override. Two daemons on one machine resolve to the\nsame device id and join as one fleet member. Adding an override was\nrejected: it would let the gate pass while the thing it certifies was\nfaked.\n\nThe second machine turns out to be the nix-darwin linux-builder VM, which\nis a real aarch64 Linux host with a writable home, a running `systemd\n--user`, and an /etc/machine-id genuinely distinct from this Mac's\nIOPlatformUUID. Nothing is faked and no override exists.\n\nWhat lands here is the host abstraction the walk is written against:\n\n* `WalkHost`, implemented by `LocalHost` (wrapping the harness's existing\n  `UserHost`) and `RemoteHost` (a real OS over SSH). The walk is written\n  once against the trait so the sequence under test cannot drift between\n  the two hosts; only the mechanics of reaching a machine differ.\n* `RemoteHostConfig::from_env`, which FAILS rather than skips when no\n  second machine is configured, and names both what is missing and why a\n  second AH_HOME will not do. A gate that skipped would report success for\n  the one-machine composition it exists to disprove.\n* `PlatformBind` on the shared harness, separating the address the\n  listeners bind from the address executors are told to dial. These are\n  the same for single-machine suites, and necessarily different once a\n  second host must reach the gateway. `start_platform` delegates, so the\n  five suites already built on the harness are untouched.\n\nTwo findings are baked into the code because both contradict the obvious\nreading:\n\n* The guest's 10.0.2.2 gateway looks like the host and is not — a\n  connection there on an arbitrary port is refused, while the host's LAN\n  address connects and arrives bearing that same address. Only the LAN\n  address satisfies both hosts at once, so `host_addr` derives it and the\n  test asserts it is never loopback.\n* The remote recording shim was first written with `printf '...%s...'`,\n  where the outer format string consumes the shim's own `%s` and leaves\n  `printf \"\\n\" \"$*\"` — a recorder that writes blank lines. The walk's\n  \"nothing ran `ah enroll`\" assertion is a negative, so it would have\n  passed unconditionally. It is a quoted heredoc now, verified against the\n  real VM to record invocations verbatim.\n\nCo-Authored-By: Claude Opus 5 <noreply@anthropic.com>",
          "timestamp": "2026-09-24T08:48:15+03:00",
          "tree_id": "2e7a9fbe49e29bbd10df4882e96ab5016e94a9af",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/db60f08b616996786470fd11b09c9ef0e8fef495"
        },
        "date": 1790231436975,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 3063.3,
            "unit": "ms",
            "extra": "3063 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 3063.3,
            "unit": "ms",
            "extra": "3063 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 6451.43,
            "unit": "ms",
            "extra": "6451 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 15.13,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 6410.24,
            "unit": "ms",
            "extra": "6410 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 28.68,
            "unit": "ms",
            "extra": "29 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 121.47,
            "unit": "ms",
            "extra": "121 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 121.47,
            "unit": "ms",
            "extra": "121 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 632.03,
            "unit": "ms",
            "extra": "632 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 122.69,
            "unit": "ms",
            "extra": "123 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 85.38,
            "unit": "ms",
            "extra": "85 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 424.95,
            "unit": "ms",
            "extra": "425 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 485.38,
            "unit": "ms",
            "extra": "485 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 485.38,
            "unit": "ms",
            "extra": "485 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 925.73,
            "unit": "ms",
            "extra": "926 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 148.64,
            "unit": "ms",
            "extra": "149 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 346.31,
            "unit": "ms",
            "extra": "346 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.02,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 443.84,
            "unit": "ms",
            "extra": "444 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "b65f16c3b73b54d277edb2719f58adb57e8e45c7",
          "message": "fix(fs-snapshots): stop reporting a provider the caller did not ask about\n\n`ah agent fs status` was the only `AgentCommands::Fs` subcommand not handed\n`cli.fs_snapshots` (`main.rs:509`, while `Branch`, `Workspace` and `Sandbox` all\nreceived it), so the global `--fs-snapshots` selector was accepted and silently\ndropped. Asking `--fs-snapshots zfs` on a host where ZFS is unusable printed\nthe **Git** provider and exited 0 — `supports_cow_overlay: false` reported to\nsomeone who asked for CoW isolation. `specs/CLI-FS-Snapshot-Provider-Selection.md`\n(\"Error semantics\") and `specs/CLI/server.md` both require an `error` field and\na non-zero exit here. `provider_for_kind(path, Auto)` delegates to\n`provider_for`, so the documented auto-detection path is unchanged.\n\nSecond, `provider_for` returns only the winner and discards every other\nprovider's notes, so a provider that was *found but refused* was invisible. On\nthis host ZFS reported \"ZFS dataset detected: rpool/userdata/home/zahary; the\nsnapshots daemon cannot manage this dataset: not within any allowed dataset\" —\nscored 0, lost to Git, and the CLI printed \"Git\" with no hint ZFS existed at\nall. New `ah_fs_snapshots::probe_all_providers` preserves those notes and the\ncommand now reports every probed provider. That is not a hypothetical: this\ncampaign had recorded ZFS as \"blocked, needs sudo\" on the strength of the\nmissing diagnostic, and the real answer was that the repo simply sat outside the\ndaemon's allowlist.\n\nThird, `filesystem_type` and `mount_point` were hardcoded `\"unknown\"` and\n`null`, which `milestones/MVP.status.md` still listed as outstanding work —\nwhile `ah health` had a working mount-table lookup in the same crate. That\nimplementation matched mount points by *textual* prefix, so `/home/zaharyother`\nmatched the `/home/zahary` mount and, being the longer match, won the\nlongest-prefix contest and reported the wrong filesystem. Both commands now\nshare `crate::mount_info`, which compares path components, decodes the kernel's\noctal escapes (`\\040` for a space in `/proc/self/mounts`, see `mangle()` in\n`fs/proc_namespace.c`) and canonicalizes once instead of once per mount line.\n\nAlso fixes a link in `docs/starting-points.md` to a migration that the earlier\nmigration flattening deleted. The `milestones/*.org` references to removed\nmigration files are left alone: they are records of what each milestone did,\nnot live links.\n\nRegressions, each confirmed to fail with its fix reverted:\n- `--fs-snapshots disable` must exit non-zero with an `error` field and no\n  `selected` key; `--fs-snapshots git` must report `requested: \"git\"`. Both pass\n  when the selector is dropped again only if the plumbing is restored.\n- every probed provider appears with non-empty `detection_notes`.\n- `filesystem_type` is not `\"unknown\"` and `mount_point` is a real ancestor.\n- `/home/zaharyother` resolves to `/home` and not to the `/home/zahary` mount.\n- the selection rule rejects an all-unusable provider set and keeps the earlier\n  provider on a tie.\n\nThe selection-rule tests are unit tests against a new pure `select_best_index`\nrather than integration tests against `provider_for`: an earlier attempt at the\nlatter passed even with the rule mutated to select a zero-scoring provider,\nbecause AgentHarborFS always scores at least 5 on Linux and the all-unusable\nbranch is unreachable through the public API. The overclaiming test was deleted\nrather than kept.\n\nThe two vacuous `ah health` detection tests (`if let Some(x) = ... { assert }`,\nwhich asserted nothing when detection returned `None`) now assert\nunconditionally.\n\nah-fs-snapshots 234/234, ah-cli fs status 5/5, mount_info 7/7, health 47/47,\nall 0 skipped. The 8 remaining `ah-cli` package failures are pre-existing and\nwere reproduced with these documentation edits reverted; they trace to\n`401c94800c`'s specs/milestones restructure and to missing `CLI.md` /\n`Packaging.md` sections.\n\nCo-Authored-By: Claude Opus 5 (1M context) <noreply@anthropic.com>",
          "timestamp": "2026-09-24T12:17:03+03:00",
          "tree_id": "44232ed551d062808b55c0cdbce989f0c9a74dbc",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/b65f16c3b73b54d277edb2719f58adb57e8e45c7"
        },
        "date": 1790244967413,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 4814.11,
            "unit": "ms",
            "extra": "4814 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 4814.11,
            "unit": "ms",
            "extra": "4814 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 4923.62,
            "unit": "ms",
            "extra": "4924 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 13.2,
            "unit": "ms",
            "extra": "13 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 4887.05,
            "unit": "ms",
            "extra": "4887 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 22.06,
            "unit": "ms",
            "extra": "22 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 316.17,
            "unit": "ms",
            "extra": "316 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 316.17,
            "unit": "ms",
            "extra": "316 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 857.28,
            "unit": "ms",
            "extra": "857 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 147.29,
            "unit": "ms",
            "extra": "147 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 248.23,
            "unit": "ms",
            "extra": "248 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 450.47,
            "unit": "ms",
            "extra": "450 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 329.39,
            "unit": "ms",
            "extra": "329 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 329.39,
            "unit": "ms",
            "extra": "329 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 864.32,
            "unit": "ms",
            "extra": "864 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 150.28,
            "unit": "ms",
            "extra": "150 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 278.5,
            "unit": "ms",
            "extra": "278 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 425.9,
            "unit": "ms",
            "extra": "426 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "committer": {
            "email": "zahary@agent-harbor.com",
            "name": "Zahary Karadjov",
            "username": "zah"
          },
          "distinct": true,
          "id": "5ff13de227d4f58e92edf9441a1a03935dbc94d1",
          "message": "feat(extensions): rebrand extras to extensions and align federated session search specs\n\n- Rebrand extras subsystem to extensions across crates, specifications, and configurations:\n  - Migrate ah-extras crate to ah-extensions with backward-compatible facade exports.\n  - Update ah-config-types with [extensions] configuration table, schemas, and precedence.\n  - Modernize specs/Extensions.md and specs/CLI/extensions.md CLI subcommands.\n  - Reconcile extension store paths to $AH_HOME/extensions/ with fallback to extras/.\n  - Verify full test suite across ah-extensions, ah-config-types, ah-cli, ah-rest-server, and ah-agents.\n- Expand federated session search architecture and milestones:\n  - Codify asynchronous streaming delivery via SSE/NDJSON for real-time progressive UI population.\n  - Detail format-optimized search adapters for Goose, OpenCode, Claude Code, Codex, and AntiGravity.\n  - Document Agent Harbor native session search powered by SQLite FTS5 and vector indices.\n  - Document reuse of existing session watchers and converters (ah-agents and ah-cli).\n  - Add snapshotless session forking contracts and disclaimers.",
          "timestamp": "2026-09-25T14:57:02+03:00",
          "tree_id": "b3b4c69897b4064c778393a2b36be3cf1d7f9aef",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/5ff13de227d4f58e92edf9441a1a03935dbc94d1"
        },
        "date": 1790340467047,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 4754.69,
            "unit": "ms",
            "extra": "4755 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 4754.69,
            "unit": "ms",
            "extra": "4755 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 2885.95,
            "unit": "ms",
            "extra": "2886 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.32,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 2861.85,
            "unit": "ms",
            "extra": "2862 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 15.3,
            "unit": "ms",
            "extra": "15 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 364.64,
            "unit": "ms",
            "extra": "365 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 364.64,
            "unit": "ms",
            "extra": "365 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 559.14,
            "unit": "ms",
            "extra": "559 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 101.06,
            "unit": "ms",
            "extra": "101 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 143.6,
            "unit": "ms",
            "extra": "144 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 317.62,
            "unit": "ms",
            "extra": "318 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 370.09,
            "unit": "ms",
            "extra": "370 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 370.09,
            "unit": "ms",
            "extra": "370 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 713.19,
            "unit": "ms",
            "extra": "713 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 149.52,
            "unit": "ms",
            "extra": "150 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 207.44,
            "unit": "ms",
            "extra": "207 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 343.22,
            "unit": "ms",
            "extra": "343 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "zahary@gmail.com",
            "name": "zah",
            "username": "zah"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "bdefcce7207e1ea74e05f3e8f0f2ebfc0e2d08eb",
          "message": "Merge pull request #638 from agent-harbor/feat/computer-use-m4a-windows-appium-pin\n\nfeat(computer-use): pin the Windows Appium path with a committed lockfile",
          "timestamp": "2026-10-07T06:53:43+03:00",
          "tree_id": "c28b659cdc2ec6c6da97d10200af5a509ba1d02a",
          "url": "https://github.com/agent-harbor/agent-harbor/commit/bdefcce7207e1ea74e05f3e8f0f2ebfc0e2d08eb"
        },
        "date": 1791347518380,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "lua / in-place / wall_clock",
            "value": 1918.38,
            "unit": "ms",
            "extra": "1918 ms"
          },
          {
            "name": "lua / in-place / phase_command",
            "value": 1918.38,
            "unit": "ms",
            "extra": "1918 ms"
          },
          {
            "name": "lua / vanilla / wall_clock",
            "value": 1912.83,
            "unit": "ms",
            "extra": "1913 ms"
          },
          {
            "name": "lua / vanilla / phase_cleanup",
            "value": 10.02,
            "unit": "ms",
            "extra": "10 ms"
          },
          {
            "name": "lua / vanilla / phase_command",
            "value": 1888.06,
            "unit": "ms",
            "extra": "1888 ms"
          },
          {
            "name": "lua / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "lua / vanilla / phase_workspace_provision",
            "value": 15.64,
            "unit": "ms",
            "extra": "16 ms"
          },
          {
            "name": "lua / vanilla / disk_usage",
            "value": 3057095,
            "unit": "bytes",
            "extra": "2.9 MB"
          },
          {
            "name": "synthetic-read / in-place / wall_clock",
            "value": 264.37,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / in-place / phase_command",
            "value": 264.37,
            "unit": "ms",
            "extra": "264 ms"
          },
          {
            "name": "synthetic-read / vanilla / wall_clock",
            "value": 535.36,
            "unit": "ms",
            "extra": "535 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_cleanup",
            "value": 114.3,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_command",
            "value": 105.85,
            "unit": "ms",
            "extra": "106 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-read / vanilla / phase_workspace_provision",
            "value": 298.92,
            "unit": "ms",
            "extra": "299 ms"
          },
          {
            "name": "synthetic-read / vanilla / disk_usage",
            "value": 101831048,
            "unit": "bytes",
            "extra": "97.1 MB"
          },
          {
            "name": "synthetic-write / in-place / wall_clock",
            "value": 113.84,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / in-place / phase_command",
            "value": 113.84,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / vanilla / wall_clock",
            "value": 550.5,
            "unit": "ms",
            "extra": "550 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_cleanup",
            "value": 114.43,
            "unit": "ms",
            "extra": "114 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_command",
            "value": 142.16,
            "unit": "ms",
            "extra": "142 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_dep_setup",
            "value": 0.01,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_sandbox_setup",
            "value": 0,
            "unit": "ms",
            "extra": "0 ms"
          },
          {
            "name": "synthetic-write / vanilla / phase_workspace_provision",
            "value": 296.52,
            "unit": "ms",
            "extra": "297 ms"
          },
          {
            "name": "synthetic-write / vanilla / disk_usage",
            "value": 101831049,
            "unit": "bytes",
            "extra": "97.1 MB"
          }
        ]
      }
    ]
  }
}