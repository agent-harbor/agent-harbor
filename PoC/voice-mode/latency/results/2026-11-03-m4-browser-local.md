# Browser voice bench: local-test (functional)

<!-- cspell:ignore 20261103-m4-browser-local webaudio -->

Stamp `20261103-m4-browser-local`, 3 repeats per utterance, host m4, created 2026-11-03T14:34:57+0200. Schema `voice-poc.latency.browser.v1`; check with `python3 check_browser_results.py results/<this file>.json`.

## Validity

Functional run against the local test page (reply via `webaudio` after 600 ms of silence and a 300 ms delay). **Not a latency measurement**: the page's reply time is its own constant. No idle requirement applies; the load is recorded anyway.

Conductor host 1-minute load over the accepted runs: 116.40–179.54

Every accepted run: the page's microphone was Chromium's fake device, and no process of the browser ran CoreAudio input or output.

## End of speech → first audible reply

| Utterance | Runs | Median (s) | Min (s) | Max (s) |
| --------- | ---- | ---------- | ------- | ------- |
| smalltalk | 3    | 0.92       | 0.90    | 0.92    |
| question  | 3    | 0.96       | 0.94    | 0.96    |
| long      | 3    | 0.88       | 0.88    | 0.90    |

## Runs

| Run                                               | First audible (s) | Last audible (s) | Last mic audio (s) | Reply match | Load before | Load after | Transcript (assistant)                               |
| ------------------------------------------------- | ----------------- | ---------------- | ------------------ | ----------- | ----------- | ---------- | ---------------------------------------------------- |
| 20261103-m4-browser-local-local-test-smalltalk-r1 | 0.90              | 3.64             | -0.02              | 0.954       | 117.30      | 116.40     | This is the local test page answering your question. |
| 20261103-m4-browser-local-local-test-smalltalk-r2 | 0.92              | 3.66             | -0.02              | 0.948       | 116.40      | 117.86     | This is the local test page answering your question. |
| 20261103-m4-browser-local-local-test-smalltalk-r3 | 0.92              | 3.66             | -0.02              | 0.948       | 117.86      | 118.41     | This is the local test page answering your question. |
| 20261103-m4-browser-local-local-test-question-r1  | 0.96              | 3.70             | 0.02               | 0.974       | 118.41      | 118.56     | This is the local test page answering your question. |
| 20261103-m4-browser-local-local-test-question-r2  | 0.94              | 3.68             | 0.02               | 0.965       | 118.56      | 119.83     | This is the local test page answering your question. |
| 20261103-m4-browser-local-local-test-question-r3  | 0.96              | 3.70             | 0.02               | 0.974       | 119.83      | 121.09     | This is the local test page answering your question. |
| 20261103-m4-browser-local-local-test-long-r1      | 0.88              | 3.62             | -0.02              | 0.982       | 121.09      | 151.22     | This is the local test page answering your question. |
| 20261103-m4-browser-local-local-test-long-r2      | 0.88              | 3.62             | -0.02              | 0.982       | 151.22      | 170.83     | This is the local test page answering your question. |
| 20261103-m4-browser-local-local-test-long-r3      | 0.90              | 3.64             | 0.00               | 0.982       | 170.83      | 179.54     | This is the local test page answering your question. |

Rejected attempts: 0.
