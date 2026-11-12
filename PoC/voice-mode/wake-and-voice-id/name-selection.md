# Choosing a Manager name (wake word)

Findings from October and November 2026 on which names work as the spoken wake word for
"{name}, …" in Agent Harbor's always-on voice mode, and as the Manager's name
generally. They feed the onboarding step that asks the user to name their
Manager. Raw reports: `report-me.md` (the developer's own voice),
`report-me-norm.md` (same, level-normalised), `report-synthetic.md`, the
`rank-*.md` tables written by `rank-names.sh`, and `rank-harby-detail.md`, the
per-setting detail of the Harby run. The names admitted to the
onboarding suggestion pool are under
[Admitted suggestion pool](#admitted-suggestion-pool), and
`check_name_pool.py` checks that pool against these tables and against
`specs/Voice-Channel.md` ("The suggestion pool").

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

### Stars and myths (November 2026)

From `rank-lyra-vega-castor-pollux-deneb-mizar-electra-juno-freya-odin-.md`
(m4, 2026-11-04). False alarms here are on the 552 clips of this batch's other
names only: no real person's recordings were on m4, so the report's
"false: real speech" column reads 0/0 and real speech was not measured. Lyra
and Vega were measured a second time.

| Name    | Detected | False alarms     | Whisper | Notes                                      |
| ------- | -------- | ---------------- | ------- | ------------------------------------------ |
| Draco   | 24/24    | none             | 16/16   |                                            |
| Electra | 24/24    | none             | 16/16   |                                            |
| Vega    | 24/24    | none             | 16/16   | second run (October: 19/24, 15/16)         |
| Apollo  | 21/24    | none             | 16/16   |                                            |
| Argus   | 21/24    | none             | 16/16   |                                            |
| Castor  | 21/24    | 6 on other names | 9/16    | "Hester"                                   |
| Caspian | 19/24    | none             | 16/16   |                                            |
| Juno    | 18/24    | none             | 16/16   |                                            |
| Zephyr  | 18/24    | none             | 15/16   |                                            |
| Orpheus | 18/24    | none             | 14/16   | "obvious"                                  |
| Mizar   | 18/24    | none             | 11/16   |                                            |
| Loki    | 18/24    | none             | 7/16    | "lockie", "lowkey"                         |
| Odin    | 17/24    | none             | 15/16   |                                            |
| Ajax    | 16/24    | none             | 14/16   |                                            |
| Freya   | 14/24    | none             | 15/16   |                                            |
| Lyra    | 12/24    | none             | 13/16   | second run (October: 21/24, 16/16); "Lara" |
| Selene  | 12/24    | none             | 4/16    | "Celine"                                   |
| Pallas  | 12/24    | none             | 2/16    | "palace"                                   |
| Ceres   | 12/24    | none             | 0/16    | "series"                                   |
| Oberon  | 9/24     | none             | 16/16   |                                            |
| Pollux  | 6/24     | none             | 16/16   |                                            |
| Deneb   | 0/24     | none             | 11/16   | "demand"                                   |
| Talos   | 0/24     | none             | 11/16   | "tell"                                     |
| Tycho   | 0/24     | none             | 4/16    | "taicho"                                   |

Lyra fell below the bar in its second run on both stages. No spotter setting
caught more than 12 of its 24 clips (`kws.json` of the run, kept under
`~/.cache/agent-harbor/voice-poc/recordings/rank-lyra-vega-…/`), so the drop
is not a trade against false alarms. Its cause was not investigated (the
clips were deleted to free disk). It shows that one run can flatter a name,
which is why a name measured more than once must meet the bar in every run.

### Helpers, scientists and old-fashioned names (November 2026)

From `rank-barnaby-cosmo-rufus-otis-hugo-ambrose-cedric-hector-leopold-.md`
(m4, 2026-11-04). As above, false alarms are on the batch's 552 clips of other
names only; real speech was not measured.

| Name     | Detected | False alarms | Whisper | Notes                      |
| -------- | -------- | ------------ | ------- | -------------------------- |
| Cedric   | 24/24    | none         | 16/16   |                            |
| Rufus    | 24/24    | none         | 16/16   |                            |
| Leopold  | 21/24    | none         | 16/16   |                            |
| Magnus   | 21/24    | none         | 16/16   |                            |
| Silas    | 21/24    | none         | 16/16   |                            |
| Darwin   | 21/24    | none         | 15/16   | also macOS's kernel and OS |
| Mortimer | 21/24    | none         | 10/16   | "more"                     |
| Wilbur   | 19/24    | none         | 14/16   | "woolba"                   |
| Ambrose  | 18/24    | none         | 16/16   |                            |
| Hector   | 18/24    | none         | 16/16   |                            |
| Rupert   | 18/24    | none         | 16/16   |                            |
| Faraday  | 16/24    | none         | 16/16   |                            |
| Volta    | 16/24    | none         | 13/16   | "vulture", "Volga"         |
| Cosmo    | 15/24    | none         | 16/16   |                            |
| Quincy   | 15/24    | none         | 15/16   |                            |
| Tobias   | 12/24    | none         | 16/16   |                            |
| Fermi    | 12/24    | none         | 7/16    | "Femi"                     |
| Hugo     | 9/24     | none         | 16/16   |                            |
| Barnaby  | 9/24     | none         | 14/16   |                            |
| Otis     | 7/24     | none         | 16/16   |                            |
| Bertram  | 6/24     | none         | 14/16   |                            |
| Turing   | 6/24     | none         | 10/16   | "check"                    |
| Edison   | 0/24     | none         | 15/16   | "Addison"                  |
| Gauss    | 0/24     | none         | 2/16    | "gorse"                    |

### Harby and its sound-alikes (November 2026)

The operator asked on 2026-11-12 whether "Harby" is a good name: whether to
add it to the suggestions, and to consider it as the default if it works well.
It was ranked exactly as the pool was, in one 24-name batch: Harby, Harbor
(the failed baseline), the 20 admitted pool names (the proposed default Vega
among them), and two sound-alikes, Harvey and Hardy. The sound-alikes were
added as confusers: they are the names most likely to be mistaken for Harby,
so its false alarms are measured against them as well as against the whole
pool. They were not proposed as candidates.

```sh
PoC/voice-mode/wake-and-voice-id/rank-names.sh \
  Harby,Harbor,Vega,Electra,Draco,Apollo,Argus,Hermes,Onyx,Rigel,Caspian,Wiggles,Marbles,Rufus,Alfred,Cedric,Leopold,Magnus,Silas,Morgan,Sparrow,Bonny,Harvey,Hardy \
  --pronounce "HARBY=HH AA1 R B IY0"
```

- **Host and versions:** m1 (macOS 26.5.2, arm64), 2026-11-12, 11:07 to
  12:12 UTC; agent-harbor `origin/agents` at `1909ba6abc`, the script as it
  is; sherpa-onnx 1.13.8 with `sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01`
  and `sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20` (chunk16 and chunk8),
  thresholds 0.1/0.2/0.3, boosts 1.0/2.0, onset rule 0.5 s; Whisper
  `mlx-community/whisper-large-v3-turbo` through mlx-whisper 0.4.3, Python
  3.11.17. Clips were written with `say -o`; nothing was played.
- **Lexicon:** "HARBY" is not in the zh-en lexicon, so the run gave it
  `HH AA1 R B IY0` with `--pronounce`, on the pattern of the lexicon's own
  HARDY (`HH AA1 R D IY0`) and HARVEY (`HH AA1 R V IY0`).
- **Real speech: not measured.** No real person's recording session existed
  on m4 or m1, so the report's "false: real speech" column reads 0/0. False
  alarms below are on the batch's 552 clips of other names only.
- **Reports:** `rank-harby-harbor-vega-electra-draco-apollo-argus-hermes-onyx-rig.md`
  (the run's table) and `rank-harby-detail.md` (every spotter setting, the
  clips that fired, the voices missed, and Whisper's transcripts).

| Name   | Detected | False alarms     | Whisper | Notes                                                     |
| ------ | -------- | ---------------- | ------- | --------------------------------------------------------- |
| Harvey | 24/24    | none             | 15/16   | sound-alike confuser; "halvi"; left out by rule 1 (below) |
| Harbor | 23/24    | none             | 6/16    | second run (October: 18/24, 5 on real speech, 10/16)      |
| Harby  | 21/24    | 6 on other names | 4/16    | "Harvey", "hubby", "hobby"; all 6 alarms on Hardy's clips |
| Hardy  | 24/24    | 3 on other names | 13/16   | sound-alike confuser; "howdy"; alarms on Harvey's clips   |

**Harby fails the bar** (at least 19/24 detected, at least 15/16 heard, no
false alarm) on two counts, and it is not admitted:

- _Detection passes:_ 21/24 at the best setting (gigaspeech, threshold 0.1,
  boost 1.0), which misses all three of Moira's clips and catches every other
  voice.
- _Recognition fails:_ Whisper heard it as the name in 4 of 16 clips
  ("Harby" 3, "Harbi" 1). It heard "Harvey" 4 times (Samantha, Daniel, Eddy,
  Flo), "hubby" 3 (Karen, Moira twice), "hobby" 2 (Rishi, Tessa) and "Habi" 1
  (Rishi), and dropped the name 2 times (Samantha and Eddy, transcripts that
  begin "check why…"). It never heard "hardly", "harbour" or "Harbor".
- _False alarms fail:_ the best setting fired 6 times, all on Hardy's clips by
  the two UK voices (Daniel and Flo), where the names differ by one
  consonant. It fired on none of the 20 pool names' or Harbor's clips at any
  gigaspeech setting. The two settings with no alarm (threshold 0.3) detect
  only 9/24 and 3/24. The phone-based zh-en spotter for Harby fires on
  Harvey's clips at every setting (5 to 18 of them; 5 to 22 alarms in all
  with Hardy's), and Harvey's spotter fires on up to 19 of Harby's clips: the
  names are acoustically close.

Harby measures worse than Vega in the same run (both 21/24 detected; heard
4/16 against 16/16; 6 alarms against none) and worse than Harbor on
recognition (4/16 against 6/16). It is therefore neither added to the
suggestion pool nor put forward as a candidate default
(`specs/Voice-Channel.md` → "The suggestion pool", names kept out).

Harbor's second run detects better than its first (23/24) but is heard as the
name in only 6/16 ("Haber" 4, "Habba" 1, the name dropped 5 times), so it
still fails. Vega meets the bar in this run too: 21/24 (missing Moira's three
clips), 16/16, no false alarm.

**The pool names in this run.** Every pool name was measured again here,
against every other pool name's clips, so this is the first measurement of
vetting rule 5 across the whole pool (synthetic clips only): no pool name
fired on another's clips. Three pool names fell below the bar (the first
three rows); the other rows are the pool names whose numbers changed.

| Name    | Detected in this run | Heard in this run | Earlier runs (detected, heard) | Misheard as in this run  |
| ------- | -------------------- | ----------------- | ------------------------------ | ------------------------ |
| Hermes  | 16/24                | 13/16             | 21/24, 16/16                   | "hernes" ×2, "holmes" ×1 |
| Onyx    | 18/24                | 16/16             | 21/24, 16/16                   |                          |
| Marbles | 24/24                | 13/16             | 19/24, 15/16                   | "models" ×2, dropped ×1  |
| Vega    | 21/24                | 16/16             | 19/24, 15/16; 24/24, 16/16     |                          |
| Bonny   | 23/24                | 16/16             | 22/24, 16/16                   |                          |
| Rigel   | 21/24                | 16/16             | 20/24, 16/16                   |                          |

The other 14 pool names measured as before: Electra, Draco, Wiggles, Rufus,
Alfred, Cedric, Morgan and Sparrow 24/24; Apollo, Argus, Leopold, Magnus and
Silas 21/24; Caspian 19/24; all 16/16 heard, none with a false alarm.

This table is deliberately not one of the candidate tables above, which
`check_name_pool.py` reads: entered there, the run would put Hermes, Onyx and
Marbles below the bar in a run, and the checker, applying the every-run rule,
would fail until they left the pool. Whether they do is the operator's
decision:

> **MN-Q19 (open, awaiting the operator, raised 2026-11-12).** Hermes (16/24
> detected, 13/16 heard), Onyx (18/24 detected) and Marbles (13/16 heard) fell
> below the bar in the 2026-11-12 run, which ranked the whole pool on synthetic
> clips without a real person's recordings. The rules read two ways.
> `specs/Voice-Channel.md` → "The suggestion pool" says that a name measured
> more than once must meet the bar in every run (Lyra is kept out that way),
> and "Admitted suggestion pool" below admits a name when it meets the bar in
> every run that measured it: by that, the three names leave the pool. But the
> spec's item 6 ties a whole-pool re-rank, and names leaving the pool after
> it, to a change of the spotter or the recogniser, and this run changed
> neither; and
> the whole-pool re-rank that MN-Q17 requires before onboarding ships is one
> with a real person's recordings, which this run was not. Should Hermes, Onyx
> and Marbles (a) leave the pool now, which makes it 17 names, with this run
> entered in the candidate tables and the spec's pool table; (b) stay until
> the whole-pool re-rank with real recordings, with this run recorded here as
> it is; or (c) something else, such as ranking them again first? Until this
> is answered, all 20 names stay in the pool, the default selection is
> unchanged, and this run's pool measurements are entered nowhere else.

## Admitted suggestion pool

The names onboarding suggests
(`specs/Voice-Channel.md` → "The suggestion pool"), each under the category
onboarding's Category dropdown shows it in (MN-Q18,
`specs/User-Onboarding.md` → "Manager Name and Voice Setup"). The spec's
table lists the same names, categories and runs; `check_name_pool.py` checks
that they agree. A name is admitted when it
meets the bar approved on 2026-11-03 (MN-Q3) in every run that measured it:
at least 19/24 detected, at least 15/16 heard as the name by Whisper, and no
false alarm. A name that meets the bar but fails vetting rule 1 on reading is
listed under [Left out by rule 1](#left-out-by-rule-1) with its reason.
"Harbor" fails the bar and is never admitted. "Harby" fails it too (4/16
heard, 6 false alarms; 2026-11-12, above) and is not admitted.

| Name    | Category               | Detected     | Whisper      | Real speech          |
| ------- | ---------------------- | ------------ | ------------ | -------------------- |
| Vega    | Classical and stars    | 19/24, 24/24 | 15/16, 16/16 | none on 41 (October) |
| Electra | Classical and stars    | 24/24        | 16/16        | not measured         |
| Draco   | Classical and stars    | 24/24        | 16/16        | not measured         |
| Apollo  | Classical and stars    | 21/24        | 16/16        | not measured         |
| Argus   | Classical and stars    | 21/24        | 16/16        | not measured         |
| Hermes  | Classical and stars    | 21/24        | 16/16        | none on 41           |
| Onyx    | Classical and stars    | 21/24        | 16/16        | none on 41           |
| Rigel   | Classical and stars    | 20/24        | 16/16        | none on 41           |
| Caspian | Classical and stars    | 19/24        | 16/16        | not measured         |
| Wiggles | Pets and playful       | 24/24        | 16/16        | none on 41           |
| Marbles | Pets and playful       | 19/24        | 15/16        | none on 41           |
| Rufus   | Pets and playful       | 24/24        | 16/16        | not measured         |
| Alfred  | Helpers and scientists | 24/24        | 16/16        | none on 41           |
| Cedric  | Helpers and scientists | 24/24        | 16/16        | not measured         |
| Leopold | Helpers and scientists | 21/24        | 16/16        | not measured         |
| Magnus  | Helpers and scientists | 21/24        | 16/16        | not measured         |
| Silas   | Helpers and scientists | 21/24        | 16/16        | not measured         |
| Morgan  | Maritime               | 24/24        | 16/16        | none on 41           |
| Sparrow | Maritime               | 24/24        | 16/16        | none on 41           |
| Bonny   | Maritime               | 22/24        | 16/16        | none on 41           |

20 names. "Real speech" is the false alarms on the developer's 41 recordings;
the 10 names first measured in November were not checked against real speech
(see the batch tables), so for them "no false alarm" covers other names'
clips only. The three sets of runs (October, and the two November batches)
were never measured against each other's clips, so vetting rule 5 holds
within each batch but has not been measured across the whole pool. Both gaps
are closed by one whole-pool run with a real person's recordings (below).
The 2026-11-12 Harby run ranked all 20 names in one batch and measured rule 5
across the pool on synthetic clips (no pool name fired on another's), but
without real recordings, so the real-speech gap remains; in that run Hermes,
Onyx and Marbles fell below the bar (MN-Q19, open, above).

Onboarding suggests all 20 names now, gaps included (MN-Q17, decided
2026-11-04 by Zahary Karadjov). The spec requires the pool to be grown and
that whole-pool run with real recordings to be made before onboarding ships
(`specs/Voice-Channel.md` → "What is suggested now, and what must happen
before onboarding ships").

This is more than the handful of names first recommended, but it is not yet
the large set the operator asked for: it gives 3 to 9 names per category, and
the helpers and scientists group has no scientist (Faraday, Volta, Fermi,
Turing, Edison and Gauss all failed).

### Left out by rule 1

- **Drake**: an ordinary word (a male duck) and the name of a widely
  discussed performer, so it is common in conversation; its notes also show
  "break".
- **Darwin**: common in a developer's conversation as the name of macOS's
  kernel and OS (`aarch64-darwin`), so a sentence can open with it.
- **Harvey**: a very common first name. It was ranked on 2026-11-12 only as a
  sound-alike confuser for Harby, not proposed as a candidate, and its clips
  are where Harby's phone-based spotter fired.

### Growing the pool

Each batch is one run of `rank-names.sh` on m4, which writes 24 names × 24
synthetic clips (about 3 s each, 16 kHz, 16-bit: about 60 MB, an estimate)
under `~/.cache/agent-harbor/voice-poc/recordings/rank-<names>/`. Each run
needs the operator's approval of the disk it uses while m4 is short of space.
In order:

1. Re-rank the whole pool in one run, against a real person's recordings, so
   that rule 5 is measured across the pool and real speech is measured for
   every name:

   ```sh
   PoC/voice-mode/wake-and-voice-id/rank-names.sh Vega,Electra,Draco,Apollo,Argus,Hermes,Onyx,Rigel,Caspian,Wiggles,Marbles,Rufus,Alfred,Cedric,Leopold,Magnus,Silas,Morgan,Sparrow,Bonny --negatives ~/.cache/agent-harbor/voice-poc/recordings/<a real person's recording session>
   ```

   The recordings are made with `record.sh` (no audio is played); none were
   on m4 on 2026-11-04, nor on m4 or m1 on 2026-11-12. The Harby run of
   2026-11-12 (on m1) ranked the whole pool in one batch but without real
   recordings, so this run is still needed.

2. New candidates, 24 per run, read against rules 1 and 2 first. For example,
   for the styles that are thinnest:

   ```sh
   PoC/voice-mode/wake-and-voice-id/rank-names.sh Pippin,Mochi,Truffle,Ziggy,Bramble,Pebble,Tinker,Capella,Antares,Spica,Andromeda,Cassius,Percival,Winston,Reginald,Archibald,Thaddeus,Galileo,Hubble,Halley,Fletcher,Nelson,Hawkins,Bligh
   ```

   Every name that meets the bar is added here, to the batch's table and to
   the pool, and the pool size in `specs/Voice-Channel.md` is changed to
   match; `check_name_pool.py` fails until both agree.

## What makes a good name

- **Two clear syllables with distinct consonants** win (Wiggles, Sprocket,
  Biscuit, Alfred, Vega, Onyx). Short is not a penalty; repeated syllables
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

Onboarding asks for the name with two dropdowns on one screen, Category and
then Name, which lists that category's admitted names and, last, "Let me choose
my own name" (MN-Q18, decided 2026-11-03 and 2026-11-06 by Zahary Karadjov;
`specs/User-Onboarding.md` → "Manager Name and Voice Setup"). The step opens
with a default selection, which the user confirms or changes. The operator
chose Classical → Lyra; Lyra then failed its second run (above), so the spec
proposes Classical → Vega, which awaits the operator's confirmation. The
default selection is not a configuration default: `voice.desktop.leader` has
none, nothing falls back to a name, and nothing is saved until the user
confirms the step. Then comes the optional "say it five times" check with the
user's voice, which also warns about sound-alikes for a name the user typed.
Every name in the suggestion pool is pre-measured with `rank-names.sh` and
meets the bar above. "Harbor" is never suggested. "Harby", which the operator
asked about on 2026-11-12, failed the bar and measured worse than Vega, so it
is not suggested and not put forward as a default.
