# Bulgarian TTS bake-off: results

<!-- cspell:disable -->

Pre-registration `PoC/voice-mode/bg-tts-bakeoff/preregistration.md` at `aec6cd7875d3`; pins.json sha256 `0bf9327e4c9aab16`. No pass/fail threshold: the operator chooses. Intervals are 95 % bootstrap over texts (10000 draws, seed 20261130).

| candidate  | CER all             | CER non-stress      | WER all             | term recall (mixed) | terms in Cyrillic | TTFA median s (p10–p90) | streamed      | RTF median (p10–p90) | peak GPU MiB | licence           |
| ---------- | ------------------- | ------------------- | ------------------- | ------------------- | ----------------- | ----------------------- | ------------- | -------------------- | ------------ | ----------------- |
| bgtts      | 0.070 (0.048–0.094) | 0.075 (0.051–0.102) | 0.165 (0.124–0.209) | 0.673 (0.510–0.833) | 9                 | 3.330 (1.645–9.748)     | not streaming | 1.127 (0.568–3.578)  | CPU          | demo only         |
| higgs      | 0.068 (0.043–0.096) | 0.076 (0.048–0.106) | 0.118 (0.083–0.154) | 0.571 (0.404–0.722) | 15                | 0.413 (0.355–0.688)     | yes           | 0.335 (0.282–0.461)  | GPU 1: 20651 | no                |
| omni-bg    | 0.059 (0.035–0.084) | 0.064 (0.037–0.092) | 0.110 (0.077–0.143) | 0.531 (0.347–0.714) | 20                | 1.109 (0.762–2.224)     | not streaming | 0.422 (0.253–0.755)  | GPU 1: 10033 | no                |
| piper      | 0.106 (0.074–0.139) | 0.112 (0.076–0.148) | 0.200 (0.154–0.246) | 0.286 (0.137–0.457) | 27                | 1.169 (0.771–1.675)     | not streaming | 0.405 (0.311–0.626)  | CPU          | yes (own process) |
| supertonic | 0.051 (0.029–0.074) | 0.056 (0.031–0.083) | 0.098 (0.067–0.129) | 0.531 (0.354–0.702) | 16                | 4.896 (3.229–8.538)     | not streaming | 1.340 (0.764–2.215)  | CPU          | yes               |

## CER per set

| candidate  | mono                | everyday            | mixed               | question            | emotion             | stress              |
| ---------- | ------------------- | ------------------- | ------------------- | ------------------- | ------------------- | ------------------- |
| bgtts      | 0.038 (0.014–0.067) | 0.026 (0.007–0.049) | 0.148 (0.096–0.206) | 0.007 (0.000–0.019) | 0.045 (0.015–0.094) | 0.032 (0.012–0.057) |
| higgs      | 0.003 (0.000–0.007) | 0.007 (0.000–0.024) | 0.193 (0.140–0.249) | 0.003 (0.000–0.008) | 0.018 (0.000–0.045) | 0.011 (0.002–0.025) |
| omni-bg    | 0.006 (0.002–0.015) | 0.004 (0.000–0.012) | 0.158 (0.100–0.218) | 0.005 (0.000–0.013) | 0.018 (0.000–0.048) | 0.021 (0.007–0.035) |
| piper      | 0.017 (0.006–0.033) | 0.022 (0.000–0.057) | 0.272 (0.210–0.332) | 0.012 (0.000–0.026) | 0.016 (0.004–0.028) | 0.066 (0.030–0.106) |
| supertonic | 0.002 (0.000–0.007) | 0.004 (0.000–0.012) | 0.143 (0.090–0.201) | 0.003 (0.000–0.008) | 0.016 (0.000–0.033) | 0.013 (0.000–0.028) |

omni-bg with the key's stress marks (secondary, never pooled): CER 0.017 (0.002–0.038) over 20 texts.

## Paired differences against bgtts

| candidate  | Δ CER non-stress      | Δ term recall          |
| ---------- | --------------------- | ---------------------- |
| higgs      | 0.001 (-0.030–0.033)  | -0.102 (-0.340–0.130)  |
| omni-bg    | -0.011 (-0.036–0.013) | -0.143 (-0.327–0.040)  |
| piper      | 0.036 (0.001–0.073)   | -0.388 (-0.569–-0.211) |
| supertonic | -0.019 (-0.043–0.005) | -0.143 (-0.348–0.057)  |

## Selection (a recommendation, not a decision)

eligible: pooled CER over the non-stress texts <= bgtts's + 0.02 and median RTF < 1; ranked by mean MOS, a tie to the lower CER; a recommendation, not a decision.

| candidate  | eligible | CER non-stress | RTF median | mean MOS | licence group |
| ---------- | -------- | -------------- | ---------- | -------- | ------------- |
| bgtts      | False    | 0.075          | 1.127      | —        | research      |
| higgs      | True     | 0.076          | 0.335      | —        | research      |
| omni-bg    | True     | 0.064          | 0.422      | —        | research      |
| piper      | False    | 0.112          | 0.405      | —        | product       |
| supertonic | False    | 0.056          | 1.340      | —        | product       |

- ranking all: pending (the MOS slots are empty until the operator's ratings are added); eligible: higgs, omni-bg
- ranking product:

omni-bg, higgs and bgtts stay demo or research choices; drama is licence-restricted.

## Copies to the listening device

- listening: 83 files, verified True
