<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore runquota incognito readmes unpacked backticked normalise unblind uncited -->

# Protocol gaps found while writing the tools

Written while implementing `check_cmd.py`, `ladder_check.py`, `blind.py`, `planted.py` and the flat-name rule
of `gen_bundles.py` against [`../experiment/protocol.md`](../experiment/protocol.md) (Draft v2) and
[`../experiment/scoring-sheet.md`](../experiment/scoring-sheet.md). Neither file was edited. Each item says
what the tools assume, so the protocol can be corrected to match or the tool changed.

## Wrong or unclear in the protocol

1. **Section 7 command example loses quoting.** `python3 -I check_cmd.py "${cmd[*]}"` joins the argv with
   spaces, so a profile name with a space (`--browser-profile "My Profile"`) is re-split by `shlex`. The tool
   also accepts the argv itself: `python3 -I check_cmd.py "${cmd[@]}"` (more than one argument is taken as argv,
   one argument as a command line). The example should use that form.
2. **Section 3.4, "three within one file, three across two files".** Ambiguous: three defects each internal to
   some file, or all three in one file; three defects each spanning two files, or all three across the same two
   files. `planted.py` uses the strictest reading, which also satisfies the others: all three within-file
   defects in `Local-Content-Addressed-Store.md`, all three cross-file defects planted in
   `Store-Daemon-And-Multi-User-Coordination.md` against a counterpart in `Local-Content-Addressed-Store.md`.
   Say which reading is meant.
3. **Section 2.1 and section 4, the `P` shape does not match what the generator packs.** The `P` sentence says
   the file "contains MANIFEST.md first, then every file listed in it, each under a `## <path>` heading".
   `ah bundle` writes no `MANIFEST.md` into a packed file and its headings are `` ## `path` `` (path in
   backticks, the form `gen_bundles.verify_packed` checks). `gen_bundles.py` keeps the packed shape unchanged,
   as instructed. Either the sentence changes (no manifest inside, backticked headings) or a step must prepend
   the manifest. The manifest text is "the same text in all three shapes" (section 2.1), so that step is a
   script that does not exist yet (see "Specified, not implemented").
4. **Section 5.1 item 2, resolver and the manifest.** "Matching the basename and heading against
   `MANIFEST.md`": the manifest lists files, not headings. `blind.py` resolves the file from the manifest and
   keeps the heading as the reviewer wrote it, minus format words. Two reviewers will word one heading two
   ways; any heading-level grouping is for judge D, not the script.
5. **Section 5.1 item 2, canonical `<path>` in a multi-repository cluster.** `RQ` spans two checkouts, so a
   bare path can be ambiguous. `blind.py` uses `<repository>/<path>` for such manifests and the bare path for
   single-repository ones. In the packed shape the heading carries only the path inside its checkout, so a
   location that names only `README.md` cannot be resolved in `RQ` (it exists in several places) and becomes
   `UNRESOLVED`; that is counted per format (scoring sheet 3.5), as the sheet already expects.
6. **Section 5.1, the changes list is "beside each file".** The list quotes the original text ("archive.zip",
   "I ran", the raw location), so putting it where a judge reads would unblind the answer.
   `blind.write_outputs` writes it next to the key (`--changes-dir`), not next to the blind copy. Confirm.
7. **Section 5.1 item 1, "after the externals section".** Section 5.2 says the externals section is the last
   section, so "after" can only be closing chatter. The tool ends the section at the next same-or-higher
   markdown heading, a horizontal rule, or the first plain-prose paragraph after at least one list item or
   table row (`find_externals_end`). A reviewer who follows the externals list with a prose paragraph of
   real content would lose it; such an answer is rare but it is a rule choice the protocol leaves open.
8. **Section 5.2 item 5 (uncited files) needs every file a location names, but only the first is resolved.**
   `blind.normalise_location` resolves the first manifest file in a location and records further files in the
   changes list (`location-extra-files`). The uncited-file script should use its own resolver over the raw
   answer (it may reuse `blind.parse_manifest` and `blind._match_entries`) or the protocol should say a
   location names one file.
9. **Section 5.1 leak test, "readable" is decided elsewhere.** `blind.draw_leak_sample` can only draw from the
   ids it is given; the hard-check script (section 5.2) that decides readability is not written, so the CLI
   takes a `--readable` file of blind ids. The protocol does not say who produces that file.
10. **Section 7 check lists the forbidden flags but no allow-list.** `check_cmd.py` implements exactly the
    stated requirements and forbidden flags. Any other flag passes (`--no-stream`, `-v`, `--browser-profile`,
    `--self-digest`, a misspelt flag that `ah` itself would reject). It also refuses three things the protocol
    does not name, to fail closed: a repeated `--timeout`, `--service` or `--incognito`; a value on a boolean
    flag (`--deep-think=false`); and a bare `--` or a global flag before the subcommand
    (`ah --api-base-url X ask ...`, which is "not an `ah ask` command"). Appendix A's own function would pass
    a repeated `--timeout 3600 --timeout 120` (first wins); `ah` is clap-based and its handling of a repeat
    is untested here.
11. **Section 2.2, Appendix B counts a path twice when it is both spec and primer.** No such path exists in the
    five clusters of the ladder, so the figures are identical (see the report); `ladder_check.py` de-duplicates
    (primer once, as section 2.1 says) and prints Appendix B's figure beside it when they differ.

## Specified, not implemented (outside the five tools asked for)

Nothing below exists in `tools/`; each is named by the protocol as a script or deliverable.

1. A joiner for the two packed files of `RQ` ("`P` for `RQ` is the two packer outputs joined, primer first, by
   a script; the joined file's sha256 is logged", section 2.1).
2. The input checker of section 3.3: three shapes hold identical file bytes, `packed.md` tokens within 5
   percent of the sum over `files/`, the six-hunk diff, and `inputs-manifest.md` (blob ids, sha256 of each
   shape, tokens).
3. Building `RS`, `LD2` and `LD3` from the planted copy. `gen_bundles.py` reads the real checkout and `ah
bundle` resolves patterns against the current directory, so substituting the seven planted files needs an
   overlay checkout (a copy of the repository with the planted files in place, with git state for the
   manifest's commit) or a `gen_bundles` option to read a file from another directory. Decide before R0.
   The manifest's commit would then be the source commit with a "planted copy" mark that does not tell the
   reviewer (the manifest goes to the reviewer).
4. Generators for `prompts/<format>.md` (and their sha256), the probe material (`f01.md` to `f13.md`), the
   section 5.2 hard-check script and the submission-log writer (`check_cmd.check_log` only validates a log).
5. `fleet-campaign ask-creds` and the `block_order` draw of section 2.4 as code (the draw is one line; no
   file holds it, so the logged `block_order` is whatever the runner types).

## Checked, consistent

- Appendix B's three lines reproduce exactly from `master-table.json`: RS 62,808, LD2 141,667, LD3 398,288,
  with 7+5, 18+5 and 99+5 paths, and the LD2 and LD3 figures inside the 15 percent bands.
- The leak-test p-values: 17 or more of 30 is 0.0072 and 15 or more is 0.0435, matching "about 0.007" and
  "about 0.04".
- The `F` file counts of section 2.1 hold for `RQ` against the real checkouts: 8 files plus `MANIFEST.md` is 9,
  with four distinct `README.md` flat names (all four are in the `runquota` checkout).
