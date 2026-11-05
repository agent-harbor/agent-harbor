# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The MiniCPM-o backend runs only the model revision its chunk-size patch
was written against (talker/minicpm.py: MODEL_REVISION, MODELING_SHA256,
check_source, chunked_generate).

Doubles, and why each is justified:
- The real model needs a 24 GB CUDA GPU, and its remote code imports
  transformers internals; neither is available here. What is under test is
  minicpm.py's own guard: which revision it asks Hugging Face for, and that
  chunked_generate refuses any source but the pinned file while still
  patching one it accepts.
- The revision test stubs `librosa` and `transformers` (not installed in
  this venv) and `huggingface_hub.snapshot_download` (it would download the
  model): the stub records the call, and AutoModel.from_pretrained stops
  the constructor right after it.
- The source tests define a small model class in a real file under
  tmp_path, with a streaming_generate whose token2wav-style loop contains
  the three lines chunked_generate edits, so check_source hashes a real file
  and chunked_generate recompiles real source. The pinned digest itself was
  read from the cached snapshot on gpu-server-002 and from the deployed
  talker's module copy (sha256 25359f89...4282 in both; the file's git blob
  hash is the snapshot's blob name e9f61c09).
"""

import hashlib
import importlib.util
import sys
import types
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "talker"))

import minicpm  # noqa: E402

FAKE_MODELING = '''
class FakeModel:
    def streaming_generate(self, tokens):
        CHUNK_SIZE = 25
        pre_lookahead = 3
        buffer = list(tokens)
        chunk_idx = 0
        while True:
            if len(buffer) >= CHUNK_SIZE + pre_lookahead:
                yield len(
                    buffer[: CHUNK_SIZE + pre_lookahead],
                ) - pre_lookahead
                buffer = buffer[CHUNK_SIZE:]
                chunk_idx += 1
            else:
                return
'''


def fake_model(tmp_path, source=FAKE_MODELING):
    path = tmp_path / "fake_modeling_minicpmo.py"
    path.write_text(source)
    spec = importlib.util.spec_from_file_location("fake_modeling_minicpmo", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.FakeModel(), hashlib.sha256(path.read_bytes()).hexdigest()


def test_the_pin_is_the_full_cached_revision():
    assert len(minicpm.MODEL_REVISION) == 40 and minicpm.MODEL_REVISION.startswith("d59117d")
    assert int(minicpm.MODEL_REVISION, 16) >= 0 and len(minicpm.MODELING_SHA256) == 64


def test_the_backend_downloads_only_the_pinned_revision(monkeypatch, tmp_path):
    calls = []

    class Stop(Exception):
        pass

    def snapshot_download(repo_id, **kw):
        calls.append((repo_id, kw))
        return str(tmp_path)

    def from_pretrained(path, **kw):
        raise Stop(path)

    import huggingface_hub

    monkeypatch.setattr(huggingface_hub, "snapshot_download", snapshot_download)
    monkeypatch.setitem(sys.modules, "librosa", types.ModuleType("librosa"))
    transformers = types.ModuleType("transformers")
    transformers.AutoModel = types.SimpleNamespace(from_pretrained=from_pretrained)
    monkeypatch.setitem(sys.modules, "transformers", transformers)
    with pytest.raises(Stop):
        minicpm.MiniCpmTalker()
    assert calls == [("openbmb/MiniCPM-o-4_5", {"revision": minicpm.MODEL_REVISION, "allow_patterns": None})]


def test_another_source_with_the_same_three_lines_is_refused(tmp_path):
    model, _ = fake_model(tmp_path)
    with pytest.raises(RuntimeError, match="is not openbmb/MiniCPM-o-4_5 revision d59117d"):
        minicpm.chunked_generate(model, 14, 12)


def test_the_accepted_source_is_patched(tmp_path):
    model, digest = fake_model(tmp_path)
    assert list(model.streaming_generate(range(78))) == [25, 25, 25]  # the model's own 25-token chunks
    patched = minicpm.chunked_generate(model, 14, 12, expected_sha256=digest)
    assert list(patched(range(53))) == [14, 12, 12, 12]
    # One byte more anywhere in the file, and the digest no longer matches.
    model, _ = fake_model(tmp_path, FAKE_MODELING + "\n# a later revision\n")
    with pytest.raises(RuntimeError, match="refusing to run it on another"):
        minicpm.chunked_generate(model, 14, 12, expected_sha256=digest)
