# Bulgarian TTS bake-off

<!-- cspell:ignore bakeoff loadavg nounits BgTTS Daria dimitar afconvert supertonic omnivoice Zonos Zyphra Higgs prereg shasum -->

Which open TTS model speaks Bulgarian best for our calls, against the two voices the call demo
offers (BgTTS and Piper)? The design is [preregistration.md](preregistration.md); the commit that
adds it with this harness and the filled `pins.json` is the pre-registration commit.

- `corpus.py`: the 100 texts per candidate (mono, everyday, mixed, question, emotion, stress) and
  omni-bg's 20 stress-marked texts.
- `pins.json`, `pins.py`: every weight file by revision; `urls` lists the downloads, `fill` writes
  each sha256 after checking it against the hub's record, `verify` refuses a mismatch.
- `engines.py`: one HTTP client per candidate. `servers/<id>/`: the containers for zonos, omni-bg,
  higgs, supertonic and bgtts. The bgtts container runs the 2026-11-26 test's `../bulgarian/tts.py`
  BgTts class with the Daria reference; its build context is `PoC/voice-mode`. piper goes through the
  call demo's service (`../bg-tts`), and drama through the operator's own SGLang-Omni server.
- `reference.py`: the Daria reference voice (`say -o`, never played).
- `bench.py`: `run`, `roundtrip`, `export`, `sheet`, `ratings`, `upload`. `analysis.py` holds the
  figures and the selection rule, `listening.py` the blind sheet and the copy.
- `check_bakeoff_results.py`: recomputes the export from its raw records (exit 0 valid, 1 invalid).

## Commands, in order

```sh
python3 reference.py --out ~/vuc-work.noindex/bg-tts-bakeoff/ref
python3 pins.py urls                                   # download each file to <models>/<local path>
python3 pins.py fill --root <models>                   # then commit: the pre-registration commit
# per candidate, under the gpu lock (owner bgtts), with its server up:
python3 bench.py run --candidate zonos --url http://<executor>:<port> --out RAW-zonos.json \
  --prereg-commit SHA --lock ~/vuc-work.noindex/gpu2-lock \
  --verify-cmd "ssh <executor> python3 <checkout>/pins.py verify --candidate zonos --root <models> --json" \
  --load-cmd "ssh <executor> cat /proc/loadavg" --gpu-cmd "ssh <executor> nvidia-smi --query-gpu=index,memory.used,memory.total --format=csv,noheader,nounits" \
  --gpus 0 --reference ref/daria-reference.wav --reference-text ref/daria-reference.txt
# bgtts: python3 pins.py verify --candidate bgtts --root <tts.py work dir>; its server holds the reference
# drama, last, from a checkout on its executor (its port is reachable only there). The lock there is
# the operator's Drama agent's: the run needs voice-mgr's go file and checks the agent still holds it.
python3 bench.py run --candidate drama --url http://127.0.0.1:8091 --out RAW-drama.json \
  --prereg-commit SHA --go-file <voice-mgr's go file> \
  --lock-owner-cmd "<prints the lock owner line>" --expect-lock-owner "<the Drama agent's owner name>" \
  --verify-cmd "python3 pins.py verify --candidate drama --hf-cache <its HF cache> --json" \
  --load-cmd "cat /proc/loadavg" --gpu-cmd "nvidia-smi --query-gpu=index,memory.used,memory.total --format=csv,noheader,nounits" \
  --gpus 0,1 --reference ref/daria-reference.wav --reference-text ref/daria-reference.txt \
  --reference-server-path <the reference WAV on that executor>
python3 bench.py roundtrip RAW-zonos.json --stt-url http://<speech executor>:8771 --prereg-commit SHA \
  --lock ~/vuc-work.noindex/gpu2-lock
python3 bench.py export RAW-*.json --roundtrip RAW-*.roundtrip.json
python3 bench.py sheet RAW-*.json                     # clips, sheet; the key stays apart
python3 bench.py upload --stage listening --dest <desk device>
python3 bench.py ratings <filled rating-sheet.csv>     # after his session
python3 bench.py export RAW-*.json --roundtrip RAW-*.roundtrip.json --ratings ~/vuc-work.noindex/bg-tts-bakeoff/ratings.json \
  --key ~/vuc-work.noindex/bg-tts-bakeoff/listening-key.json
python3 bench.py upload --stage by-model --dest <desk device> --raw RAW-*.json
python3 check_bakeoff_results.py results/<date>-bg-tts-bakeoff.json
```

`run --dev N` makes a development call of N texts. It skips the pre-registration check, is
marked as such and is never exported. WAVs, raw records and the key live under
`~/vuc-work.noindex/bg-tts-bakeoff/` and are never committed. Nothing in the harness plays audio.

Tests: `python -m pytest -c tests/pytest.ini tests` (standard library and pytest). Every test
writes its own log under `~/.cache/agent-harbor/voice-poc/test-logs/`.
