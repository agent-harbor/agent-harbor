# MiniCPM-o speech-decoder (TTS) serving spike

<!-- cspell:ignore logits prereg inductor cudagraph cudagraphs multinomial NUMBA numba minicpm -->

Does a CUDA graph take MiniCPM-o's speech-token decoder from about 10 ms per
token to 3 ms or less? This one-afternoon spike measures the TTS decode step
three ways, on the model revision the talker runs
(`d59117d19ddb8a28a62f1b5f4e3b34ac48d510a4`):

- **variant 0:** eager, the way the remote code runs it today;
- **variant 1:** `torch.compile` of the TTS backbone in mode "default" (the
  model authors' recipe);
- **variant 2:** a `StaticCache` and `torch.compile` in mode
  "reduce-overhead", so CUDA graphs cover the whole decode step, sampling
  included.

The governing text is § 4 of
`~/.local/state/voice-mgr/vuc-minicpm-serving-2026-11-26.md`, approved by
Zahary Karadjov on 2026-11-26 (the "MiniCPM-o serving spike" section of
`vuc-first-wave-answers-2026-11-25-addendum.md`). Nothing here is
integrated into `../minicpm.py`; that is a later, separately approved step.

## The pre-registration

[`prereg.json`](prereg.json) fixes these before any run:

- the conversation: first_audio.py's instructions, its "Hello!" warm-up,
  then its 10 prompts twice, the way `--replies 20` cycles them;
- greedy decoding: greedy text, and for the speech tokens the remote
  code's own logits pipeline with the arg-max in place of
  `torch.multinomial`;
- the variants and the runs: one process each, in the order capture, v0,
  v1_cold, v2_cold, v1_warm, v2_warm;
- the metrics and how they are computed;
- the pass bar for variant 2, and the fallback for variant 1;
- the validity conditions.

The bar for variant 2:

- the median step is at most 3 ms;
- the p90 step is at most 5 ms, on the replays that ran while GPU server 2's
  load1 was at least 30. If no replay did, the p90 is judged on all of them
  and the verdict says that load was never reached;
- the greedy tokens equal variant 0's on 20 of 20 prompts;
- the peak GPU memory is at most 0.5 GB above variant 0's;
- the warm-start compile takes at most 2 minutes.

If variant 2 fails, the verdict says whether variant 1's median step is at
most 6 ms.

## Files

- [`tts_decode_spike.py`](tts_decode_spike.py) runs on the GPU. The capture
  loads the model through `minicpm.MiniCpmTalker` and records the TTS
  conditions and the remote loop's own greedy tokens. Each variant run then
  replays those conditions. Its module docstring says what the replay
  reproduces from the remote code.
- [`spike_analysis.py`](spike_analysis.py) computes the figures and the verdict,
  and writes the export (`export`). It uses only the standard library.
- [`check_spike_results.py`](check_spike_results.py) checks an export. It
  verifies the pre-registration commit, then recomputes the summary and the
  verdict.
- [`tests/`](tests) holds the scoring and checker tests, with their
  negative controls:
  `python -m pytest -q -c tests/pytest.ini tests` (pytest only; no torch).

## Running it (phase 2, under the driver's GPU server 2 lock)

The driver stops the voice-talker container and holds the lock. On
GPU server 2, with this directory copied to `~/vuc-spike/code`:

```sh
docker run --rm --name vuc-spike --device nvidia.com/gpu=0 \
  -v $HOME/voice-poc/hf:/hf -v $HOME/vuc-spike:/spike \
  -e SPIKE_HOST=gpu-server-002 -e SPIKE_OWNER="$(id -u):$(id -g)" \
  --entrypoint python voice-talker:latest \
  /spike/code/tts_decode_spike.py all --work /spike/work
```

Then, on Mac M4, with `~/vuc-spike/work/spike-raw.json` copied back:

```sh
python3 spike_analysis.py export spike-raw.json --prereg-commit <sha> \
  --out results/<date>-tts-decode-spike.json
python3 check_spike_results.py results/<date>-tts-decode-spike.json
```

Nothing is played aloud, and no audio is written.
