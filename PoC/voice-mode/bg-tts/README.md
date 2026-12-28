# Bulgarian TTS service (voice-tts-bg)

<!-- cspell:ignore dimitar BgTTS MioCodec WavLM beleata didodo Aratako unpickle unpickles unpickling Emilia YODAS espeak noindex Daria afconvert sinc Licences rhasspy amphion hifitts Libriheavy unilm torchaudio pickletools safetensors ffplay -->

Two Bulgarian voices behind Kokoro-FastAPI's HTTP shape, on the CPU, for the
call demo's two Bulgarian cascades (`../call-demo/README.md` § Bulgarian
cascades). The cascaded talker (`../conductor/cascade.py`) needs no new TTS
code for them.

| Model      | Voice                                            | Engine                                         | Where it runs       |
| ---------- | ------------------------------------------------ | ---------------------------------------------- | ------------------- |
| `piper-bg` | Piper bg_BG-dimitar (medium), 22.05 kHz → 24 kHz | piper-tts 1.8.0 (GPL-3.0), its `piper` program | a child process     |
| `bgtts`    | BgTTS-38M-V2, dimitar's timbre, 24 kHz           | BgTTS's own model code on torch CPU, MioCodec  | the service process |

## API

- `POST /v1/audio/speech` with `{"model": "piper-bg" | "bgtts", "voice": "dimitar", "input": "...",
"response_format": "pcm" | "wav"}` returns 24 kHz mono PCM16. `stream` is accepted; the
  sentence's audio is sent once it is whole. `speed` other than 1 is refused (400).
- `GET /health`: 200 `{"status": "healthy", "models": {...}}` once every model is loaded;
  503 while loading or after a model failed to load (its error is in `errors`).
- `GET /v1/models`, `GET /v1/audio/voices`.

## Files

- `server.py`: the HTTP service and the two engines.
- `piper_proc.py`: Piper as its own process (the GPL boundary).
- `bgtts_engine.py`: BgTTS-38M-V2, loaded safely.
- `safe_load.py`: checkpoint loading that never runs code from a checkpoint.
- `pins.py`: every model file, by revision and sha256; `python pins.py fetch|verify --root DIR`.
- `resample.py`: windowed-sinc resampling, numpy only.
- `cascade_smoke.py`: one Bulgarian turn per cascade against the real services.
- `Dockerfile`, `requirements.txt`, `requirements-piper.txt`, `deploy.sh`: the container.

## Licences and provenance (checked 2026-11-27)

- **Piper's engine is GPL-3.0-or-later.** That covers piper-tts
  ([OHF-Voice/piper1-gpl](https://github.com/OHF-Voice/piper1-gpl)) and espeak-ng, which it uses
  for phonemes. The service never imports it. It runs the stock `piper` program as a child process
  and talks to it over pipes, using the program's own `--output-dir` protocol. The container
  installs piper-tts in its own venv (`/opt/piper`), so the service's interpreter cannot import it.
  `tests/test_piper_proc.py` checks both points.
- **The bg_BG-dimitar voice is CC0.** Its `MODEL_CARD` names the OHF-Voice/voice-datasets dataset,
  fine-tuned from the CC0 rdh voice. The repository, rhasspy/piper-voices, is MIT. The pinned
  revision is `5ec43b186ef9`.
- **BgTTS-38M-V2:**
  - **The repository.** The authoritative one is `beleata74/BgTTS-38M-V2`, by its author: the card's
    citation and every sample URL name it. `didodo11/BgTTS-38M-V2`, which the Bulgarian test pinned,
    is a Hugging Face "Duplicate from beleata74/BgTTS-38M-V2". That copy's only commit, of
    2026-10-18, copies revision `3f6ca06b3ca7`, and every file is byte-identical (the same git and
    LFS object ids).
  - **The pin.** It now names the original: `beleata74/BgTTS-38M-V2@3f6ca06b3ca78352eb00d8e96349c0bedaa3d2f1`.
    `checkpoint_inference.pt` has sha256 `b072815b…a8ef`, and `pins.py` lists every file.
  - **The licence.** It is Apache-2.0, as stated in the card's metadata and in its License section.
    The repository has no LICENSE file, and the earlier V1 card says the same.
  - **Not documented.** The card does not say what the 1,537 hours of training data are, or under
    which terms they were used.
- **MioCodec-25Hz-24kHz** (the codec BgTTS decodes with) is MIT, by its card and the `miocodec`
  package's LICENSE. Its card lists four training sets: amphion/Emilia-Dataset, mls_sidon
  (CC BY 4.0), hifitts-2 (CC BY 4.0) and Libriheavy (Apache-2.0). Emilia's original part is
  CC BY-NC-4.0, and its Emilia-YODAS part is CC BY 4.0. The card does not say which part was used.
- **WavLM base+** (MioCodec's encoder, used once to make the speaker embedding) is MIT
  (microsoft/unilm). torchaudio redistributes it from download.pytorch.org, and the file is pinned
  by sha256.

**What this means.** Every model and code licence is permissive (Apache-2.0, MIT, CC0). BgTTS's
training data is undocumented, and MioCodec may have been trained on non-commercial data. So
`bgtts` is fit for the internal call demo, but it is not cleared for a product until both questions
are answered.

## Loading without unpickling code

BgTTS's own loader (`model.load_for_inference`) calls `torch.load(..., weights_only=False)`.
torchaudio loads WavLM through `torch.hub.load_state_dict_from_url`, whose `weights_only` defaults
to False. Either call would run any code a checkpoint carries. This service uses neither, and has
three layers (`safe_load.py`):

1. **A scan.** `pickletools` reads every pickle without executing it, and any global outside a
   small allow-list (the tensor-rebuild helpers and storage types) is refused.
2. **A restricted load.** The checkpoint is loaded with `torch.load(weights_only=True)`.
3. **A process-wide setting.** `TORCH_FORCE_WEIGHTS_ONLY_LOAD=1` is set before torch is imported,
   so a library's `weights_only=False` loads weights only too.

MioCodec's weights are safetensors. BgTTS's Python modules are imported only after their sha256
matches the pin. `tests/test_safe_load.py` holds the negative controls: a checkpoint whose payload
would create a directory is refused by each layer, and the directory never appears.

## Running it

On Mac M4, for development (a venv with `requirements.txt` plus `requirements-piper.txt`):

```sh
python pins.py fetch --root ~/vuc-work.noindex/bgc/models     # about 1.1 GB
python server.py --models ~/vuc-work.noindex/bgc/models --piper-bin <venv>/bin/piper --port 8773
```

On GPU server 2 it runs as its own container, `voice-tts-bg`, on port 8773, **CPU only**. The
container gets no GPU device and is limited to 6 CPUs. The voice-campaign driver deploys it; a
track agent does not:

```sh
./deploy.sh download   # the pinned files into ~/voice-poc/bg-tts-models on the host, sha256-checked
./deploy.sh            # build, start, wait for /health, warm both models
./deploy.sh status
```

Never run `piper` by hand without `--output-dir`, `--output-file` or `--output-raw`: with none of
them it plays the audio on the host's speakers when ffplay is installed.

## Tests (no microphone, no playback, no GPU server)

```sh
python -m pytest -c tests/pytest.ini tests
```

The tests use only the venv, plus two environment variables when they are set:

- `BG_TTS_PIPER_BIN`: the real piper program. With it, a test checks that the speech comes from a
  child process.
- `BG_TTS_MODELS`: the pinned files. With it, a test scans the real checkpoints.

Each test writes its own log under `~/.cache/agent-harbor/voice-poc/test-logs/`.
