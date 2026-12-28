# Bulgarian voice test

<!-- cspell:ignore Daria dimitar BgTTS bul speaches afconvert normaliser -->

Can our voice stack understand and speak Bulgarian, including Bulgarian
mixed with English code identifiers? The design is
[preregistration.md](preregistration.md), committed before any measured call.

- `fixture.py`: the 80 sentences (30 B-mono, 40 B-mix, 10 E-ctl) and a
  secondary English set, rendered with macOS Daria (`say -o`, then
  `afconvert`), never played; the manifest is
  [corpora/bg-fixture-manifest.json](corpora/bg-fixture-manifest.json).
- `scoring.py`: the normaliser, CER, WER, identifier recall, identifiers in
  Cyrillic, bootstrap intervals.
- `bg_stt.py`: the 12 STT conditions against GPU server 2's voice-stt and
  the TTS round trip (both under the GPU server 2 lock), and development calls.
- `tts.py`: Piper bg_BG-dimitar, BgTTS-38M-V2 and MMS-TTS `bul`
  (comparison only, non-commercial) on Mac M4's CPU, pinned by revision and
  sha256 (`requirements-tts.txt` pins the venv); the real-time factor.
- `stress.py`, `stress/`: the blind stress-pair sheet for a native speaker.
- `export.py`, `check_bulgarian_results.py`: the export
  (`results/<date>-bulgarian.{json,md}`) and its checker (exit 0 valid, 1
  invalid).

Tests: `python -m pytest -c tests/pytest.ini tests` with the venv
(`~/vuc-work.noindex/bg/venv`) or any Python with pytest; every test writes
its own log under `~/.cache/agent-harbor/voice-poc/test-logs/`.
