<!-- cspell:disable -->

# VUC-R3 answer patterns, spoken (2026-11-22-m1-mini-r3-spoken)

101 answers, corpus sha256 `9fe76c90b8ddb4e1a39525efe7a7fa5ec2985578a8a0db4b6e4e4b949f1fd593`; bench: r3_bench.py.

## Result

Parsed right: 92 / 101 (91.1%); rounds to OK: median 1, p10 0.0, p90 2.0 over 93 answers (cancel left out), 0 failed. Threshold (spoken run: >= 90 % and median <= 1): **PASS**.

| expected kind | answers | parsed right |
| ------------- | ------- | ------------ |
| confirm       | 12      | 12           |
| cancel        | 8       | 8            |
| replace       | 32      | 26           |
| spell         | 10      | 8            |
| drop_item     | 7       | 7            |
| reanchor_item | 6       | 6            |
| scratch       | 8       | 8            |
| ambiguous     | 6       | 5            |
| no_match      | 12      | 12           |

## Misparsed

- r3a023 (task): 'not sqlite-vec, ptrent' expected {'kind': 'replace', 'target': 'sqlite-vec', 'replacement': 'Qdrant'}, parsed {'kind': 'replace', 'target': 'sqlite-vec', 'start': 59, 'end': 69, 'replacement': 'ptrent', 'form': 'not'}
- r3a026 (call): 'Not option B. Option A.' expected {'kind': 'replace', 'target': 'option B', 'replacement': 'option A'}, parsed {'kind': 'ambiguous', 'form': 'replace', 'reason': "2 ways to split 'option B. Option A'"}
- r3a035 (task): 'replace sqlite-vec with ptrent' expected {'kind': 'replace', 'target': 'sqlite-vec', 'replacement': 'Qdrant'}, parsed {'kind': 'replace', 'target': 'sqlite-vec', 'start': 59, 'end': 69, 'replacement': 'ptrent', 'form': 'change'}
- r3a046 (call): "It's LedgerWriter" expected {'kind': 'replace', 'target': 'LedgerWriter', 'replacement': 'LedgerReader'}, parsed {'kind': 'replace', 'target': 'LedgerWriter', 'start': 26, 'end': 38, 'replacement': 'LedgerWriter', 'form': 'its'}
- r3a050 (review2): "It's waitForRead." expected {'kind': 'replace', 'target': 'waitForReadBack', 'replacement': 'waitForIdle'}, parsed {'kind': 'replace', 'target': 'waitForReadBack', 'start': 24, 'end': 39, 'replacement': 'waitForRead', 'form': 'its'}
- r3a052 (task): 'it is gvector' expected {'kind': 'replace', 'target': 'sqlite-vec', 'replacement': 'pgvector'}, parsed {'kind': 'replace', 'target': 'sqlite-vec', 'start': 59, 'end': 69, 'replacement': 'gvector', 'form': 'its'}
- r3a053 (task): 'spell it sqlite-vec' expected {'kind': 'spell', 'target': 'sqlite-vec', 'spelled': 'SQLITE-VSS'}, parsed {'kind': 'no_match', 'reason': "cannot spell 'sqlite-vec'"}
- r3a054 (task): 'Spell it lowercase sqlite-vss' expected {'kind': 'spell', 'target': 'sqlite-vec', 'spelled': 'sqlite-vss'}, parsed {'kind': 'spell', 'target': 'sqlite-vec', 'start': 59, 'end': 69, 'spelled': 'sqlitevss'}
- r3a088 (review3): 'change the day.' expected {'kind': 'ambiguous'}, parsed {'kind': 'no_match', 'reason': "no target of 'the day' is in the read-back"}
