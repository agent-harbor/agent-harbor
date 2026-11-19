# Public channel probe fixtures

Recorded responses of the public release channels, used by
`tests/check-public-channels-test` (`just test-check-public-channels`) to run
`scripts/check-public-channels.sh` offline.

`v0.6.17-recorded-2026-11-13/` holds one `<key>.head` (response headers, as
`curl -I` or `curl -D` printed them) and, for requests the probe reads the body
of, one `<key>.body` per URL. The key is the URL without its scheme with `/`
written `__` (`pc_fixture_key` in `scripts/lib/public-channels.sh`). The files
are real responses, taken from the live channels on 2026-11-13 with the release
at v0.6.17: the website page, the APT, YUM, Arch and Alpine indexes, the
Homebrew formula, the install script, the nixpkgs package expression, and the
headers (including the 404s) of the download paths and release redirects. The
state they record is the real one of that day: the website and the release
repository answer 404 anonymously, APT and YUM carry stale `1.0` packages, the
cask is missing, the install script maps an Intel Mac, and the nixpkgs package
is at 0.6.16. One file was recorded later: `arch.agent-harbor.com__x86_64__agent-harbor.db.head`
(HTTP 404, 2026-11-19), taken when the probe began to read `agent-harbor.db`, the file pacman
fetches; that file was never uploaded, so the Arch row of that day was unreadable too. The test builds its "all channels current", "lagging" and
"unreadable" scenarios by copying this directory and editing the copy.

Only cookies, the content-security-policy header and per-request ids are
removed from the recorded headers (`pc_scrub_headers`), and the CR of each
header line's CRLF ending is dropped so the files are committed with LF.

## Re-recording

```sh
mkdir -p tests/fixtures/public-channels/<new-directory>
CHANNEL_RECORD_DIR=$PWD/tests/fixtures/public-channels/<new-directory> \
  scripts/check-public-channels.sh <version>
```

The probe writes each live response it reads into that directory. The test's
expectations describe the recorded day, so update them with the recording.
