window.BENCHMARK_DATA = {
  "lastUpdate": 1771518987884,
  "repoUrl": "https://github.com/blocksense-network/agent-harbor",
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
      }
    ]
  }
}