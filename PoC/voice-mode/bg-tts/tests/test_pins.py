# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The pins (pins.py): a file whose sha256 differs is refused at fetch and at
verify. Fetch is tested against file:// URLs in a temporary directory (no
network): what is under test is the hash check, not the download."""

import hashlib

import pytest

import pins


def fake_pins(tmp_path, content: bytes, pinned: bytes):
    src = tmp_path / "src.bin"
    src.write_bytes(content)
    return {"t": {"dir": "t", "what": "test", "revision": "x",
                  "files": [(src.as_uri(), "file.bin", hashlib.sha256(pinned).hexdigest())]}}


def test_fetch_and_verify_accept_the_pinned_file(tmp_path, monkeypatch):
    monkeypatch.setattr(pins, "PINS", fake_pins(tmp_path, b"weights", b"weights"))
    root = tmp_path / "models"
    pins.fetch(root, min_free_gib=0)
    assert pins.verify(root) == [] and (root / "t" / "file.bin").read_bytes() == b"weights"


def test_negative_control_a_changed_file_is_refused(tmp_path, monkeypatch):
    monkeypatch.setattr(pins, "PINS", fake_pins(tmp_path, b"tampered", b"weights"))
    root = tmp_path / "models"
    with pytest.raises(SystemExit, match="sha256"):
        pins.fetch(root, min_free_gib=0)
    assert not (root / "t" / "file.bin").exists() and not list((root / "t").glob("*.part"))
    (root / "t" / "file.bin").write_bytes(b"tampered")  # put there by hand
    assert "pinned" in pins.verify(root)[0]
    assert "missing" in pins.verify(tmp_path / "elsewhere")[0]


def test_every_pin_has_a_sha256_and_a_fixed_revision():
    for name, pin in pins.PINS.items():
        assert pin["revision"] and pin["files"], name
        for url, _local, sha in pin["files"]:
            assert len(sha) == 64 and int(sha, 16) >= 0, (name, url)
            assert "/resolve/main/" not in url, f"{name}: {url} follows a branch, not a revision"
    assert set(pins.NEEDS["bgtts"]) == {"bgtts", "miocodec", "wavlm", "piper-bg"}
