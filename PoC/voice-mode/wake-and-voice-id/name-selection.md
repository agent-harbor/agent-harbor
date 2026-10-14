# Choosing a Manager name (wake word)

Findings from October 2026 on which names work as the spoken wake word for
"{name}, …" in Agent Harbor's always-on voice mode, and as the Manager's name
generally. They feed the onboarding step that asks the user to name their
Manager. Raw reports: `report-me.md` (the developer's own voice),
`report-me-norm.md` (same, level-normalised), `report-synthetic.md`, and the
`rank-*.md` tables written by `rank-names.sh`.

## How names are measured

Two stages decide whether "{name}, …" was meant for the Manager:

1. **Keyword spotter** (always on, cheap): sherpa-onnx KWS, either the
   gigaspeech 3.3M word-piece model or the zh-en 3M phoneme model. A hit only
   counts when the name starts within 0.5 s of the start of speech (the
   _onset rule_), which removes every mid-sentence mention ("the harbor is…").
2. **Speech recognition** of the utterance: the name must also be the first
   word of the transcript. Whisper large-v3-turbo (the conversational
   prototypes' recogniser) is the reference here.

`rank-names.sh Name1,Name2,…` renders each name in 3 phrases with 8 macOS
voices (US, UK, Irish, Indian, South African, Australian, two "Eddy/Flo"
voices), runs both spotters at several thresholds, counts false alarms on
every other name's clips and on a real person's recordings (none of which
contain the candidate), and checks what Whisper hears. Synthetic voices are
more consistent than people, so the numbers are optimistic; the final check
is always the user's own voice (`record.sh --name X --sections positive`).

## The developer's own voice (41 recordings, `report-me.md`)

- **"Harbor" is a poor wake word for this speaker.** The spotter caught 5 of
  11 "Harbor, …" (7/11 after normalising the quiet recording level), and
  fired on "Arbor Day…" and "Harvard…". Even Whisper large-v3-turbo heard the
  name as "hardware", "however" or "I will" in about 40% of utterances, while
  transcribing the rest of each sentence correctly. The name collides with
  common sentence openers, so no detector fixes it.
- Whisper tiny, the cheap confirmation model, misheard every one of these
  utterances; it is too small for accented speech and must not be a hard gate.
- **Voice ID works.** All five speaker models separated the speaker from the
  synthetic impostors completely; NeMo TitaNet-small scored the speaker 0.43
  at worst against 0.18 for the closest impostor, at 36 ms per utterance.
- The microphone input level was 27%; recordings peaked at about −20 dBFS.

## Short and letter names: "PA" ("Пи Ей")

- Whisper hears "P.A." perfectly (6/6 synthetic clips), and "PA" never fired
  on the developer's 41 recordings.
- The cheap spotters struggle: the word-piece model caught 0/6, the phoneme
  model 4/6 once given the letter pronunciation `P IY1 EY1` by hand (its
  lexicon reads the "A" as the article, `AH0`). Two letter-names give a small
  spotter little to work with.
- Viable routes for such names: a small streaming recogniser as the wake
  detector (more CPU, any name or language), a personal wake model trained
  from the user's samples, or a longer phrase ("Hey PA").

## Candidate names (synthetic voices)

"Detected" = name-first utterances caught (24 per name); false alarms are on
other names' clips (408–552) and on the developer's 41 recordings; "Whisper"
= first word transcribed as the name (16 per name). Best spotter setting per
name.

### Pets

| Name     | Detected | False alarms     | Whisper | Notes                            |
| -------- | -------- | ---------------- | ------- | -------------------------------- |
| Wiggles  | 24/24    | none             | 16/16   |                                  |
| Sprocket | 24/24    | none             | 13/16   |                                  |
| Biscuit  | 24/24    | none             | 14/16   |                                  |
| Marbles  | 19/24    | none             | 15/16   |                                  |
| Jarvis   | 19/24    | 1 on real speech | 16/16   | (fictional assistant, reference) |
| Waffles  | 18/24    | none             | 14/16   |                                  |
| Pickles  | 17/24    | none             | 14/16   |                                  |
| Nugget   | 17/24    | none             | 16/16   |                                  |
| Oreo     | 16/24    | none             | 12/16   |                                  |
| Juniper  | 14/24    | none             | 15/16   |                                  |
| Bandit   | 14/24    | none             | 12/16   |                                  |
| Wombat   | 13/24    | none             | 15/16   |                                  |
| Noodle   | 13/24    | none             | 16/16   |                                  |
| Harbor   | 18/24    | 5 on real speech | 10/16   | baseline                         |
| Bowser   | 10/24    | none             | 3/16    | heard as "Bosa"                  |
| Kiki     | 4/24     | none             | 16/16   | repeated syllable                |
| Gizmo    | 2/24     | none             | 13/16   |                                  |
| Zuzu     | 1/24     | none             | 16/16   | repeated syllable                |

### Classical, stars, scientists, helpers, stones

| Name     | Syllables | Detected | False alarms | Whisper | Notes                            |
| -------- | --------- | -------- | ------------ | ------- | -------------------------------- |
| Alfred   | 2         | 24/24    | none         | 16/16   | butler archetype; common name    |
| Jasper   | 2         | 23/24    | none         | 13/16   | "Jesper"                         |
| Hermes   | 2         | 21/24    | none         | 16/16   | also a fashion brand             |
| Lyra     | 2         | 21/24    | none         | 16/16   |                                  |
| Onyx     | 2         | 21/24    | none         | 16/16   |                                  |
| Rigel    | 2         | 20/24    | none         | 16/16   | pronunciation varies by language |
| Nestor   | 2         | 19/24    | none         | 13/16   | "next"                           |
| Vega     | 2         | 19/24    | none         | 15/16   |                                  |
| Lovelace | 2         | 18/24    | none         | 14/16   |                                  |
| Jeeves   | 1         | 16/24    | none         | 14/16   |                                  |
| Cicero   | 3         | 14/24    | none         | 16/16   |                                  |
| Triton   | 2         | 14/24    | none         | 12/16   |                                  |
| Seneca   | 3         | 12/24    | none         | 13/16   |                                  |
| Athena   | 3         | 12/24    | none         | 15/16   |                                  |
| Orion    | 3         | 9/24     | none         | 15/16   |                                  |
| Minerva  | 3         | 7/24     | none         | 12/16   |                                  |
| Kepler   | 2         | 7/24     | none         | 11/16   |                                  |
| Neptune  | 2         | 7/24     | none         | 16/16   |                                  |
| Ptolemy  | 3         | 6/24     | none         | 13/16   |                                  |
| Calypso  | 3         | 6/24     | none         | 15/16   |                                  |
| Cobalt   | 2         | 5/24     | none         | 14/16   |                                  |
| Euler    | 2         | 4/24     | none         | 1/16    | "spoiler", "EULA"                |
| Altair   | 2         | 2/24     | none         | 4/16    | "alter"                          |
| Polaris  | 3         | 0/24     | none         | 13/16   |                                  |

### Maritime and pirates

Kraken and Rackham are missing from the zh-en lexicon and were given
`K R AA1 K AH0 N` and `R AE1 K AH0 M` (`rank-names.sh --pronounce`).

| Name       | Syllables | Detected | False alarms     | Whisper | Notes                                  |
| ---------- | --------- | -------- | ---------------- | ------- | -------------------------------------- |
| Morgan     | 2         | 24/24    | none             | 16/16   | Henry Morgan; also a common first name |
| Sparrow    | 2         | 24/24    | none             | 16/16   | Jack Sparrow; also the bird            |
| Drake      | 1         | 23/24    | none             | 15/16   | Francis Drake; "break"; a common word  |
| Bonny      | 2         | 22/24    | none             | 16/16   | Anne Bonny                             |
| Marlin     | 2         | 21/24    | none             | 14/16   | "morning"                              |
| Rackham    | 2         | 21/24    | 9 on other names | 11/16   | "reckon"                               |
| Calico     | 3         | 17/24    | none             | 15/16   | Calico Jack                            |
| Flint      | 1         | 17/24    | none             | 14/16   | a common word                          |
| Sinbad     | 2         | 15/24    | none             | 14/16   |                                        |
| Magellan   | 3         | 15/24    | none             | 16/16   |                                        |
| Barnacle   | 3         | 15/24    | none             | 13/16   |                                        |
| Galleon    | 3         | 15/24    | 3 on other names | 12/16   | "scallion"                             |
| Nemo       | 2         | 14/24    | none             | 16/16   |                                        |
| Nautilus   | 3         | 12/24    | none             | 16/16   |                                        |
| Hornblower | 3         | 11/24    | none             | 15/16   |                                        |
| Kraken     | 2         | 11/24    | none             | 15/16   | "crack"                                |
| Poseidon   | 3         | 11/24    | none             | 10/16   | "positon"                              |
| Ahab       | 2         | 9/24     | none             | 11/16   |                                        |
| Ishmael    | 2         | 7/24     | none             | 14/16   |                                        |
| Corsair    | 2         | 3/24     | none             | 13/16   |                                        |

## What makes a good name

- **Two clear syllables with distinct consonants** win (Wiggles, Sprocket,
  Biscuit, Alfred, Lyra, Onyx). Short is not a penalty; repeated syllables
  (Kiki, Zuzu) and vowel-heavy or long names (Orion, Polaris, Athena) are.
- **It must read as a name, and be rare in conversation.** Ordinary words
  (Mentor, Sage, Flint), homophones (Sirius / serious), very common first
  names and existing assistants (Alexa, Siri) are excluded before measuring.
- **It must not collide with sentence openers** in the user's accent; this
  is what sinks "Harbor" for the developer and cannot be seen on synthetic
  voices, hence the voice check during onboarding.
- **Easy to say in many languages**: Greek/Latin and star names travel well.
- Nothing on the shortlists ever fired on another name or on real speech.

## Recommendation for onboarding

Suggest about five names across styles (for example Lyra, Vega, Onyx, Hermes,
Alfred, with a maritime option such as Bonny or Morgan and a playful one such
as Wiggles), shuffled, plus "Let me choose my
own name"; then the optional "say it five times" check with the user's voice,
which also warns about sound-alikes for a name the user typed. Every name in
the suggestion pool is pre-measured with `rank-names.sh`.
