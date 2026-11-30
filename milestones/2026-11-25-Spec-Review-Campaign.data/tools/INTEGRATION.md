<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore runquota chatgpt incognito argv sha256sum unplanted -->

# Integration of the experiment tools on one file layout

Status: integrated and checked offline on 2026-11-26; nothing was submitted and `experiment/SUBMISSIONS-APPROVED`
does not exist. The harness (`run_cell.py`), the blinding script (`blind.py`), the planted-copy builder
(`planted.py`) and the new input builder (`build_inputs.py`) all derive every path from one module,
[`layout.py`](layout.py). Open protocol points are in [`PROTOCOL-GAPS-2.md`](PROTOCOL-GAPS-2.md) (items 1 to 3, 16
settled; 18 to 27 new).

## The layout

| What                  | Path (relative to `experiment/` unless noted)                                              |
| --------------------- | ------------------------------------------------------------------------------------------ |
| Prompt of one cell    | `inputs/<cell>/prompt.txt` (43 copies, committed; small)                                   |
| Shape P               | `<bulk>/<cluster>/packed.md` (`MANIFEST.md` first, then the packer output)                 |
| Shape F               | `<bulk>/<cluster>/files/<flat name>` (`MANIFEST.md` among them, uploaded last)             |
| Shape Z               | `<bulk>/<cluster>/archive.zip` (the same flat directory, deterministic)                    |
| Ladder manifest       | `<bulk>/LD2/MANIFEST.md`, `<bulk>/LD3/MANIFEST.md` (rungs have only shape P)               |
| Probe canaries        | `<bulk>/PR-F13/canaries.tsv`, `<bulk>/PR-Z/canaries.tsv` (read by `check`, never uploaded) |
| Recorded hashes       | `inputs-manifest.md`, `<sha256>  <key>` lines, one digest and one key per line             |
| Where `<bulk>` is     | `--inputs-dir`, else `SPEC_REVIEW_INPUTS_DIR`, else `inputs/bulk-root.txt`, else `inputs/` |
| Planted copy record   | `inputs/planted-manifest.json` (hashes and blob ids only, no defect text)                  |
| Answer, attempt 1     | `answers/raw/<cell>.md`, `.stderr`, `.delivery`, `.meta.json`, `.check.json`               |
| Answer, attempt N >=2 | `answers/raw/<cell>.a<N>.md` and the same suffixes (`.a2.stderr`, ...)                     |
| Submission log        | `submission-log.tsv` (21 columns, `answer_path` is the answer path above)                  |

Decisions that settled the three conflicts of `PROTOCOL-GAPS-2.md`:

- **Answers.** Protocol section 6 and `blind.py` win: `answers/raw/<cell>[.a<N>].*`. The per-attempt directory of
  the first harness is gone. `blind.py blind --root experiment --seed S` takes the scored attempt of each cell (the
  last one whose saved check says `ok`) and its `MANIFEST.md` through `layout.py`; a retry is keyed `<cell>.a2`.
- **Recorded hashes.** `sha256sum` lines. Keys are `<cluster>/packed.md`, `<cluster>/archive.zip`,
  `<cluster>/files/<name>`, `<cluster>/MANIFEST.md` and `<cell>/prompt.txt`. `layout.parse_recorded_hashes` is the
  only parser; `build_inputs.py` writes the lines and `--check` re-reads them.
- **Upload flag.** One flag for every shape, `layout.UPLOAD_FLAG = "--upload"` (config key `attach_flag`
  overrides it). P, F and Z are all native uploads; `--attach-file` is the text-concatenating alias.

## Build and check

```bash
d=milestones/2026-11-25-Spec-Review-Campaign.data
python3 -I $d/tools/planted.py build --source ~/m/dev/reprobuild-specs --out <scratchpad>/planted-v2 --root $d/experiment
python3 -I $d/tools/build_inputs.py --out-dir <scratchpad>/m2/inputs --bundles-dir <scratchpad>/m2/bundles-v2 \
    --prompts-dir <scratchpad>/m2/prompts --planted-dir <scratchpad>/planted-v2
python3 -I $d/tools/build_inputs.py --check          # exit 0: every recorded hash matches, 43 cells complete
python3 -I $d/tools/run_cell.py plan <cell> --dry-run
```

What the builder did on 2026-11-26 (all from `master-table-v2.json`; no repository was modified, no working tree
was read; every blob came from `git ls-tree` / `cat-file` at the pinned commit):

| Input                | Source                                                                                                                                               |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `RQ`, `BP` (P, F, Z) | `bundles-v2` output copied after its snapshots were checked against the pinned commits; `RQ` `packed.md` is the manifest plus the two packer outputs |
| `RS` (P, F, Z)       | built from the snapshot with the planted copy in place (`read_snapshot`, `make_files_dir`, `make_zip`, `run_pack` of `gen_bundles`)                  |
| `LD2`, `LD3` (P)     | `RS` plus `rb-hcr-and-codetracer-integration` (plus `rb-build-engine-and-incremental-invalidation`), primer once, the planted copy in place          |
| `PR-F13`, `PR-Z`     | 13 files `f01.md` .. `f13.md` (and the same count in the zip) with their own canaries, plus `MANIFEST.md`                                            |
| Prompts              | `make_prompts.py` output per cell; rungs use the `RS` prompt; probes and the marker test from protocol 3.3 and rule 2                                |

Commits: `reprobuild-specs` `c40c09c3b9e2`, `runquota` `3fc2f25820ab`, `metacraft-specs` `49cf2624df1f`. Without
the planted edits the `RS` packed file reproduces the unplanted `gen_bundles` output byte for byte (recorded in
`inputs-manifest.md`). The six planted defects (three within `Ephemeral-State-Leases.md`, three across
`Named-Runnable-Edges.md` and `Ephemeral-State-Leases.md`) are in the `RS` files, zip and packed file and in both
rungs; `--check` proves the planted copy, not the source, is what each holds.

## `plan <cell> --dry-run` for all 43 cells

No approval file exists. Each run printed the argv, passed `check_cmd`, and showed the prompt and input hashes;
the last column counts files whose sha256 matches the record (prompt, uploads and `MANIFEST.md`). Result:
**43 of 43 exit 0**.

| Cell          | Exit | Service | Format | Uploads | Prompt sha256  | Input sha256   | Hashes matching |
| ------------- | ---: | ------- | ------ | ------: | -------------- | -------------- | --------------- |
| `PR-M-GM`     |    0 | gemini  | -      |       0 | `564ffcac9fe0` | `-`            | 1/1             |
| `PR-Z-CG`     |    0 | chatgpt | Z      |       1 | `a0a8049bda36` | `8785597e6a59` | 2/2             |
| `PR-F13-CG`   |    0 | chatgpt | F      |      14 | `46fa6bbc61c3` | `e60994b8637c` | 15/15           |
| `RQ-P-CG-r1`  |    0 | chatgpt | P      |       1 | `dda1aa7d658a` | `bedf6f4f5f36` | 3/3             |
| `RQ-P-GM-r1`  |    0 | gemini  | P      |       1 | `dda1aa7d658a` | `bedf6f4f5f36` | 3/3             |
| `RQ-F-CG-r1`  |    0 | chatgpt | F      |       9 | `0f8494bd3381` | `519a1708ad9c` | 10/10           |
| `RQ-F-GM-r1`  |    0 | gemini  | F      |       9 | `0f8494bd3381` | `519a1708ad9c` | 10/10           |
| `RQ-Z-CG-r1`  |    0 | chatgpt | Z      |       1 | `cacb7217c7a6` | `909833b5efdf` | 3/3             |
| `RQ-Z-GM-r1`  |    0 | gemini  | Z      |       1 | `cacb7217c7a6` | `909833b5efdf` | 3/3             |
| `RS-P-CG-r1`  |    0 | chatgpt | P      |       1 | `faac7de80576` | `367e1ac84319` | 3/3             |
| `RS-P-GM-r1`  |    0 | gemini  | P      |       1 | `faac7de80576` | `367e1ac84319` | 3/3             |
| `RS-F-CG-r1`  |    0 | chatgpt | F      |      15 | `1d9aeec592d5` | `d5012738c019` | 16/16           |
| `RS-Z-CG-r1`  |    0 | chatgpt | Z      |       1 | `d323c85828ee` | `c5f013efacba` | 3/3             |
| `BP-P-CG-r1`  |    0 | chatgpt | P      |       1 | `1043d86e4608` | `e038238cefa3` | 3/3             |
| `BP-P-GM-r1`  |    0 | gemini  | P      |       1 | `1043d86e4608` | `e038238cefa3` | 3/3             |
| `BP-F-CG-r1`  |    0 | chatgpt | F      |      10 | `b6d7afc46324` | `90b5910c0f24` | 11/11           |
| `BP-F-GM-r1`  |    0 | gemini  | F      |      10 | `b6d7afc46324` | `90b5910c0f24` | 11/11           |
| `BP-Z-CG-r1`  |    0 | chatgpt | Z      |       1 | `7e9898142cc9` | `06d4c2407da4` | 3/3             |
| `BP-Z-GM-r1`  |    0 | gemini  | Z      |       1 | `7e9898142cc9` | `06d4c2407da4` | 3/3             |
| `RQ-P-CG-r2`  |    0 | chatgpt | P      |       1 | `dda1aa7d658a` | `bedf6f4f5f36` | 3/3             |
| `RQ-P-GM-r2`  |    0 | gemini  | P      |       1 | `dda1aa7d658a` | `bedf6f4f5f36` | 3/3             |
| `RQ-F-CG-r2`  |    0 | chatgpt | F      |       9 | `0f8494bd3381` | `519a1708ad9c` | 10/10           |
| `RQ-F-GM-r2`  |    0 | gemini  | F      |       9 | `0f8494bd3381` | `519a1708ad9c` | 10/10           |
| `RQ-Z-CG-r2`  |    0 | chatgpt | Z      |       1 | `cacb7217c7a6` | `909833b5efdf` | 3/3             |
| `RQ-Z-GM-r2`  |    0 | gemini  | Z      |       1 | `cacb7217c7a6` | `909833b5efdf` | 3/3             |
| `RS-P-CG-r2`  |    0 | chatgpt | P      |       1 | `faac7de80576` | `367e1ac84319` | 3/3             |
| `RS-P-GM-r2`  |    0 | gemini  | P      |       1 | `faac7de80576` | `367e1ac84319` | 3/3             |
| `RS-F-CG-r2`  |    0 | chatgpt | F      |      15 | `1d9aeec592d5` | `d5012738c019` | 16/16           |
| `RS-Z-CG-r2`  |    0 | chatgpt | Z      |       1 | `d323c85828ee` | `c5f013efacba` | 3/3             |
| `BP-P-CG-r2`  |    0 | chatgpt | P      |       1 | `1043d86e4608` | `e038238cefa3` | 3/3             |
| `BP-P-GM-r2`  |    0 | gemini  | P      |       1 | `1043d86e4608` | `e038238cefa3` | 3/3             |
| `BP-F-CG-r2`  |    0 | chatgpt | F      |      10 | `b6d7afc46324` | `90b5910c0f24` | 11/11           |
| `BP-F-GM-r2`  |    0 | gemini  | F      |      10 | `b6d7afc46324` | `90b5910c0f24` | 11/11           |
| `BP-Z-CG-r2`  |    0 | chatgpt | Z      |       1 | `7e9898142cc9` | `06d4c2407da4` | 3/3             |
| `BP-Z-GM-r2`  |    0 | gemini  | Z      |       1 | `7e9898142cc9` | `06d4c2407da4` | 3/3             |
| `LD2-P-CG-r1` |    0 | chatgpt | P      |       1 | `faac7de80576` | `88728be11b54` | 3/3             |
| `LD2-P-GM-r1` |    0 | gemini  | P      |       1 | `faac7de80576` | `88728be11b54` | 3/3             |
| `LD2-P-CG-r2` |    0 | chatgpt | P      |       1 | `faac7de80576` | `88728be11b54` | 3/3             |
| `LD2-P-GM-r2` |    0 | gemini  | P      |       1 | `faac7de80576` | `88728be11b54` | 3/3             |
| `LD3-P-CG-r1` |    0 | chatgpt | P      |       1 | `faac7de80576` | `53841768bd0c` | 3/3             |
| `LD3-P-GM-r1` |    0 | gemini  | P      |       1 | `faac7de80576` | `53841768bd0c` | 3/3             |
| `LD3-P-CG-r2` |    0 | chatgpt | P      |       1 | `faac7de80576` | `53841768bd0c` | 3/3             |
| `LD3-P-GM-r2` |    0 | gemini  | P      |       1 | `faac7de80576` | `53841768bd0c` | 3/3             |

`run` without the approval file still refuses and writes nothing:

```text
$ python3 -I tools/run_cell.py run LD3-P-GM-r2 --attempt 1
REFUSED:
  SUBMISSIONS-APPROVED does not exist: submissions are not approved
  no browser profile configured for gemini (decision D12)
  gemini-isolation.txt (marker-test precondition record) does not exist
```

The complete output of one dry run (the marker test, which has no attachment):

```json
{
  "cell": "PR-M-GM",
  "kind": "marker",
  "service": "gemini",
  "format": "",
  "argv": [
    "ah",
    "ask",
    "--deep-think",
    "--incognito",
    "--non-interactive",
    "--service",
    "gemini",
    "--timeout",
    "3600",
    "--no-stream",
    "-v",
    "--prompt-file",
    "<data>/experiment/inputs/PR-M-GM/prompt.txt"
  ],
  "command": "ah ask --deep-think --incognito --non-interactive --service gemini --timeout 3600 --no-stream -v --prompt-file <data>/experiment/inputs/PR-M-GM/prompt.txt",
  "prompt_path": "<data>/experiment/inputs/PR-M-GM/prompt.txt",
  "prompt_sha256": "564ffcac9fe03abfbe51ea2990c9d2b3724a019d8ac0fd5b4581550f016bc65b",
  "uploads": [],
  "expected_uploads": [],
  "input_sha256": "-",
  "profile": "-",
  "driver": "electron",
  "timeout_s": 3600,
  "warnings": ["no browser profile configured for gemini (decision D12)"],
  "hashes": [
    {
      "key": "PR-M-GM/prompt.txt",
      "path": "<data>/experiment/inputs/PR-M-GM/prompt.txt",
      "recorded": "564ffcac9fe03abfbe51ea2990c9d2b3724a019d8ac0fd5b4581550f016bc65b",
      "bytes": 72,
      "sha256": "564ffcac9fe03abfbe51ea2990c9d2b3724a019d8ac0fd5b4581550f016bc65b",
      "status": "match"
    }
  ],
  "dry_run": {
    "problems": [],
    "ok": true
  }
}
```

An `F` cell prints one `--upload <file>` per flat file, `MANIFEST.md` last (RS: 15, BP: 10, RQ: 9, `PR-F13`: 14);
a `P` or `Z` cell prints one `--upload`. For example `RS-Z-CG-r1`:

```text
ah ask --deep-think --incognito --non-interactive --service chatgpt --timeout 3600 --no-stream -v --prompt-file <data>/experiment/inputs/RS-Z-CG-r1/prompt.txt --upload <bulk>/RS/archive.zip
```

## Tests

| File                   | Command                                 | Result       |
| ---------------------- | --------------------------------------- | ------------ |
| `test_run_cell.py`     | `python3 -I tools/test_run_cell.py`     | 98 tests, OK |
| `test_blind.py`        | `python3 -I tools/test_blind.py`        | 29 tests, OK |
| `test_planted.py`      | `python3 -I tools/test_planted.py`      | 24 tests, OK |
| `test_build_inputs.py` | `python3 -I tools/test_build_inputs.py` | 39 tests, OK |
| `test_check_cmd.py`    | `python3 -I tools/test_check_cmd.py`    | 28 tests, OK |
| `test_gen_bundles.py`  | `python3 -I tools/test_gen_bundles.py`  | 42 tests, OK |
| `test_make_prompts.py` | `python3 -I tools/test_make_prompts.py` | 19 tests, OK |
| `test_ladder_check.py` | `python3 -I tools/test_ladder_check.py` | 25 tests, OK |

Changes to existing tests, with the reason: `test_run_cell.py` moved the fixture's prompts to
`inputs/<cell>/prompt.txt`, the recorded-hash keys to the new grammar, and the answer path assertion to
`answers/raw/RQ-P-CG-r1.md` (the layout decision); 14 tests were added (all 43 cells dry-run in a miniature
tree, changed or unrecorded or missing inputs, the layout paths, the bulk directory order, one upload flag).
`test_blind.py` gained one test (`--root`). `test_planted.py` replaced the seven-file store cluster by the nine
files of `rb-test-edges-daemons-and-resources` (the synthetic-repository tests are unchanged) and gained the
manifest, blob id, nested path and pinned commit tests; the real-repository tests run at the table's pinned
commit. The fixtures are hermetic: throwaway git repositories and a fake `ah`, justified in each file header.

## Not integrated

- `RUN-CELL.md`, `protocol.md` (sections 3.3, 6, 7, 10), `scoring-sheet.md` and `test_check_cmd.py` still describe the
  old paths and the `--attach-file` spelling; they belong to other owners (see the requests in the report).
- The ladder prompt keeps the `RS` neighbour line (item 19); the probe prompts and canary filler are generated here
  (items 18 and 26).
- D13 (the interim `P` join and flat-name scripts) is unanswered; building does not need it, running `RQ`, `F` and `Z`
  cells does (item 23).
- The planted diff and key are not in the repository (item 20).
