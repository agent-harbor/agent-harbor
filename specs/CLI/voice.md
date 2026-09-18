# AH CLI: Voice Interface

[← Back to CLI Overview](README.md)

---

### 18) Voice (`ah voice`)

Developer and debugging commands for the voice processing pipeline. See [Voice-Channel.md](../Voice-Channel.md). For task submission via voice, use `ah task --voice-input`.

#### ah voice record

```text
ah voice record [OPTIONS]

DESCRIPTION
  Record audio from microphone and save to file.

OPTIONS
  --output <PATH>            Output file path (default: recording.wav)
```

#### ah voice transcribe

```text
ah voice transcribe <FILE>

DESCRIPTION
  Transcribe an audio file using the configured ASR provider.
```

#### ah voice correct

```text
ah voice correct <TEXT>

DESCRIPTION
  Test domain error correction on text input.
```

#### ah voice rebuild-dictionary

```text
ah voice rebuild-dictionary

DESCRIPTION
  Rebuild the domain dictionary from the Semantic Index vocabulary.
```

#### ah voice voices

```text
ah voice voices

DESCRIPTION
  List available TTS voices.
```



---
[← Back to CLI Overview](README.md)
