#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The channel 3 upload of the Linux portable tarballs.

specs/Packaging.md § Linux portable tarball authentication: each release
publishes SHA256SUMS for its portable tarballs and SHA256SUMS.asc, a detached
signature with the release GPG key (GPG_KEY_ID, as release.yml names it);
latest/ carries the same two files, written last.

Mock justification: rclone is a fake that records each destination and the
uploaded bytes, because the real one needs R2 credentials and writes to the
production bucket. gpg and sha256sum run for real, with a throwaway key in a
temporary GNUPGHOME.
"""

import hashlib
import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UPLOAD = ROOT / "scripts" / "upload-linux-portable-cloudflare.sh"
BUCKET = "r2:downloads-agent-harbor/linux"

FAKE_RCLONE = """#!/usr/bin/env bash
src="" dst=""
for a in "$@"; do
  case "$a" in
  --*|copyto) ;;
  *) if [[ -z "$src" ]]; then src="$a"; else dst="$a"; fi ;;
  esac
done
printf '%s\\n' "$dst" >>"$FAKE_RCLONE_LOG"
cp "$src" "$FAKE_RCLONE_STORE/$(printf '%s' "$dst" | tr '/:' '__')"
"""


class LinuxPortableUpload(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if shutil.which("gpg") is None:
            raise unittest.SkipTest("gpg is not on PATH (the dev shell provides it)")
        cls.work = Path(tempfile.mkdtemp())
        bin_dir = cls.work / "bin"
        bin_dir.mkdir()
        rclone = bin_dir / "rclone"
        rclone.write_text(FAKE_RCLONE)
        rclone.chmod(rclone.stat().st_mode | stat.S_IXUSR)
        cls.gnupg = cls.work / "gnupg"
        cls.gnupg.mkdir(mode=0o700)
        env = {**os.environ, "GNUPGHOME": str(cls.gnupg)}
        subprocess.run(
            ["gpg", "--batch", "--passphrase", "", "--quick-gen-key",
             "release-test@example.invalid", "ed25519", "sign", "never"],
            env=env, check=True, capture_output=True)
        listing = subprocess.run(
            ["gpg", "--batch", "--with-colons", "--list-secret-keys"],
            env=env, check=True, capture_output=True, text=True).stdout
        cls.key_id = next(line.split(":")[9] for line in listing.splitlines()
                          if line.startswith("fpr:"))
        dist = cls.work / "dist"
        dist.mkdir()
        cls.tarball = dist / "agent-harbor-portable-0.7.0-x86_64-linux.tar.gz"
        cls.tarball.write_bytes(b"portable tarball bytes")
        cls.store = cls.work / "store"
        cls.store.mkdir()
        cls.log = cls.work / "rclone.log"
        cls.result = subprocess.run(
            ["bash", str(UPLOAD), "--version", "v0.7.0", "--artifact-dir", str(dist)],
            env={**env, "PATH": f"{bin_dir}:{os.environ['PATH']}",
                 "FAKE_RCLONE_LOG": str(cls.log), "FAKE_RCLONE_STORE": str(cls.store),
                 "CLOUDFLARE_ACCOUNT_ID": "a", "R2_ACCESS_KEY_ID": "k",
                 "R2_SECRET_ACCESS_KEY": "s", "GPG_KEY_ID": cls.key_id},
            capture_output=True, text=True)
        cls.env = env

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.work, ignore_errors=True)

    def stored(self, dest):
        return self.store / dest.replace("/", "_").replace(":", "_")

    def destinations(self):
        return self.log.read_text().split() if self.log.exists() else []

    def test_tarball_is_uploaded_to_versioned_and_latest_paths(self):
        # Control: what the script does today.
        self.assertEqual(self.result.returncode, 0, self.result.stderr)
        dests = self.destinations()
        self.assertIn(f"{BUCKET}/v0.7.0/agent-harbor-portable-0.7.0-x86_64-linux.tar.gz", dests)
        self.assertIn(f"{BUCKET}/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz", dests)

    @unittest.expectedFailure
    def test_release_publishes_a_signed_sha256sums_and_latest_copies_it_last(self):
        self.assertEqual(self.result.returncode, 0, self.result.stderr)
        dests = self.destinations()
        sums = f"{BUCKET}/v0.7.0/SHA256SUMS"
        sig = f"{BUCKET}/v0.7.0/SHA256SUMS.asc"
        self.assertIn(sums, dests, "the release publishes no SHA256SUMS for its portable tarballs")
        self.assertIn(sig, dests, "the release publishes no SHA256SUMS.asc")
        digest = hashlib.sha256(self.tarball.read_bytes()).hexdigest()
        self.assertIn(f"{digest}  {self.tarball.name}", self.stored(sums).read_text().splitlines())
        verify = subprocess.run(
            ["gpg", "--batch", "--verify", str(self.stored(sig)), str(self.stored(sums))],
            env=self.env, capture_output=True, text=True)
        self.assertEqual(verify.returncode, 0, verify.stderr)
        for name in ("SHA256SUMS", "SHA256SUMS.asc"):
            latest = f"{BUCKET}/latest/{name}"
            self.assertIn(latest, dests)
            self.assertEqual(self.stored(latest).read_bytes(),
                             self.stored(f"{BUCKET}/v0.7.0/{name}").read_bytes())
        self.assertEqual(set(dests[-2:]),
                         {f"{BUCKET}/latest/SHA256SUMS", f"{BUCKET}/latest/SHA256SUMS.asc"},
                         "latest/ SHA256SUMS and its signature are not written last")


if __name__ == "__main__":
    unittest.main()
