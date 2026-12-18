# Spoken verdict answers: results

VCP-M1j's `vcp_m1j_verdict_answers`, recorded 2026-12-18 (`tests/test_verdict_answers_spoken.py`).
Speech: macOS say -o, 16 kHz mono PCM16; nothing played, no audio kept here. Recognition: the cascade's speech service (OpenAI-compatible /v1/audio/transcriptions), model `deepdml/faster-whisper-large-v3-turbo-ct2`, language en, no prompt.

| Utterance                 | Voice    | Transcript                | Parsed  | Expected |      |
| ------------------------- | -------- | ------------------------- | ------- | -------- | ---- |
| Yes.                      | Samantha | Yes.                      | confirm | confirm  | pass |
| Yes.                      | Daniel   | Yes.                      | confirm | confirm  | pass |
| Correct.                  | Samantha | Correct.                  | confirm | confirm  | pass |
| Correct.                  | Daniel   | Correct.                  | confirm | confirm  | pass |
| OK, go ahead.             | Samantha | Okay, go ahead.           | confirm | confirm  | pass |
| OK, go ahead.             | Daniel   | Okay, go ahead.           | confirm | confirm  | pass |
| Confirm.                  | Samantha | Confirm.                  | doubt   | doubt    | pass |
| Confirm.                  | Daniel   | Confirm.                  | doubt   | doubt    | pass |
| Change it to Friday.      | Samantha | Change it to Friday.      | change  | change   | pass |
| Change it to Friday.      | Daniel   | Change it to Friday.      | change  | change   | pass |
| Not Alice, Bob.           | Samantha | Not Alice. Bob.           | change  | change   | pass |
| Not Alice, Bob.           | Daniel   | Not Alice. Bob.           | change  | change   | pass |
| Discard.                  | Samantha | discard                   | discard | discard  | pass |
| Discard.                  | Daniel   | Discard                   | discard | discard  | pass |
| Drop it.                  | Samantha | Drop it.                  | discard | discard  | pass |
| Drop it.                  | Daniel   | Drop it.                  | discard | discard  | pass |
| Later.                    | Samantha | Later.                    | later   | later    | pass |
| Later.                    | Daniel   | Later.                    | later   | later    | pass |
| Undo.                     | Samantha | Undo.                     | undo    | undo     | pass |
| Undo.                     | Daniel   | Undo.                     | undo    | undo     | pass |
| Hmm, I'm not sure.        | Samantha | Hmm, I'm not sure.        | doubt   | doubt    | pass |
| Hmm, I'm not sure.        | Daniel   | Um, I'm not sure.         | doubt   | doubt    | pass |
| What was the second part? | Samantha | What was the second part? | doubt   | doubt    | pass |
| What was the second part? | Daniel   | What was the second part? | doubt   | doubt    | pass |
| Next.                     | Samantha | Next                      | next    | next     | pass |
| Next.                     | Daniel   | Next.                     | next    | next     | pass |

26 of 26 as the spec says. In the engine, with these transcripts: an undo said right after the confirm's "Done" reverses it, an undo after the spec's 10 s changes nothing, and "next" while the read-back waits is asked about.

"Confirm." is heard exactly, yet parses as doubt: the read-back ends "Confirm, change, or discard?", but "confirm" is not in `confirm_words` (Voice-Read-Back.md § Configuration), so this answer is asked about again rather than confirming. The expectation follows the spec as it stands; changing it is a spec decision.
