# Browser voice bench: chatgpt (measurement)

<!-- cspell:ignore 20261117-m1-browser-chatgpt webaudio -->

Stamp `20261117-m1-browser-chatgpt`, 3 repeats per utterance, host m1-mini, created 2026-11-17T04:10:39+0200. Schema `voice-poc.latency.browser.v1`; check with `python3 check_browser_results.py --host-mode m1-mini results/<this file>.json`.

**Everyday-use figures: measured on m1-mini, the operator's desktop, under its everyday load (decided 2026-11-04 by Zahary Karadjov). They are not idle-host figures and are not comparable in absolute terms with the m4 VMP-M2 baseline.**

## Validity

Measurement on m1-mini under its everyday load (`--host-mode m1-mini`, guard.EverydayThreshold; Q15, decided 2026-11-16 by Zahary Karadjov): every accepted run has m1-mini's 1-minute load and memory pressure recorded before and after it, beside the run below, and no load limit applies. Every run was signed in and isolated.

Load limit: each run started with m1-mini's 1-minute load at most 16 (`--max-load`; the operator's decision of 2026-11-17 by Zahary Karadjov, "load at most 16"). The load after a run is recorded, not limited.

Conductor host 1-minute load over the accepted runs: 4.08–8.42

Every accepted run: the page's microphone was Chromium's fake device, and no process of the browser ran CoreAudio input or output.

## End of speech → first audible reply

| Utterance | Runs | Median (s) | Min (s) | Max (s) |
| --------- | ---- | ---------- | ------- | ------- |
| smalltalk | 3    | 1.58       | 1.32    | 1.72    |
| question  | 3    | 2.96       | 2.00    | 3.18    |
| long      | 3    | 2.58       | 2.22    | 3.00    |

## Runs

| Run                                              | First audible (s) | Last audible (s) | Last mic audio (s) | Reply match | Load before | Load after | Memory pressure before / after | Transcript (assistant) |
| ------------------------------------------------ | ----------------- | ---------------- | ------------------ | ----------- | ----------- | ---------- | ------------------------------ | ---------------------- |
| 20261117-m1-browser-chatgpt-chatgpt-smalltalk-r1 | 1.72              | 3.82             | -0.02              | –           | 4.08        | 7.49       | warning / warning              | –                      |
| 20261117-m1-browser-chatgpt-chatgpt-smalltalk-r2 | 1.58              | 4.26             | -0.02              | –           | 7.49        | 7.99       | warning / warning              | –                      |
| 20261117-m1-browser-chatgpt-chatgpt-smalltalk-r3 | 1.32              | 4.44             | 0.00               | –           | 7.99        | 8.42       | warning / warning              | –                      |
| 20261117-m1-browser-chatgpt-chatgpt-question-r1  | 3.18              | 4.48             | 0.02               | –           | 8.42        | 7.58       | warning / warning              | –                      |
| 20261117-m1-browser-chatgpt-chatgpt-question-r2  | 2.00              | 14.08            | 0.00               | –           | 7.58        | 6.44       | warning / warning              | –                      |
| 20261117-m1-browser-chatgpt-chatgpt-question-r3  | 2.96              | 16.34            | 0.00               | –           | 6.44        | 7.37       | warning / warning              | –                      |
| 20261117-m1-browser-chatgpt-chatgpt-long-r1      | 3.00              | 4.06             | -0.08              | –           | 7.37        | 5.63       | warning / warning              | –                      |
| 20261117-m1-browser-chatgpt-chatgpt-long-r2      | 2.22              | 8.60             | -0.06              | –           | 5.63        | 5.22       | warning / warning              | –                      |
| 20261117-m1-browser-chatgpt-chatgpt-long-r3      | 2.58              | 5.08             | -0.06              | –           | 5.22        | 5.16       | warning / warning              | –                      |

Rejected attempts: 0.
