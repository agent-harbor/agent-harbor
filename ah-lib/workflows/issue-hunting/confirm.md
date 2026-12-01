# Confirm One Provisional Issue

You are given one issue whose defect no test captures yet. Either it is provisional: someone
inferred the defect from reading, and nobody has watched it fail. Or it is open: someone
measured it by hand, and the test its fix will owe has not been written. Your job is to make
it fail, with a test built for that, or to find out that it does not. The method is the
section "Confirming: the adversarial test" of `guides/Provisional-Issues.md` in ah-lib. This
prompt is that section as a task.

You work from the record. You have not been given the finder's reasoning and you do not need
it. Where the record is not enough to work from, what it lacks is part of your answer.

## The issue

{{ISSUE}}

## Repositories

{{REPOSITORIES}}

## The tracker

{{TRACKER}}

{{GUIDANCE}}

## Steps

1. **Sync.** Bring the repository that holds the issue, and the repository that owns the
   behaviour, to the branch each one lands work on. Work in a working copy of your own.
2. **Check that you can run a test at all.** Build the owning repository the way its own
   instructions say, and run one existing test near the code in question. If that does not
   work here and a substitute does, such as the same compiler version obtained another way,
   use the substitute and say so in the record: what was substituted, and that whoever lands
   the fix reruns the test the repository's own way. If nothing works, stop: the outcome is
   `COULD_NOT_RUN`, and `blocked_by` says what stopped you.
3. **Re-read the cited text at the head.** If the defect is no longer there, the outcome is
   `DEFECT_GONE`: name the commit that removed it. If only the wording moved, note the new
   quotes in `record_corrections`.
4. **Decide what the test is judged against.** The issue's expected behaviour cites a document
   or says "Not specified. Proposed:". Most issues need no decision before their test can be
   written. An expectation that is only proposed is not a reason to stop, and neither is a
   remedy that is still undecided: write the test against the proposal, say in the test's
   header that it encodes a proposal, and set `expectation_proposed` in your answer. Stop only
   when no statement can be named that the behaviour would violate and the record proposes
   none, or when two statements conflict on exactly the behaviour the test would assert and
   the project's own order of authority does not say which governs. Then do not choose. The
   outcome is `NEEDS_DECISION`, and `question` states the question, the possible answers with
   the statements behind each, and what each answer would change. Judge the record part by
   part: test the claims that can be tested today, and list the rest in `not_covered`.
5. **Write the adversarial test.**
   - It encodes the expected behaviour, and is built to provoke the specific failure the issue
     describes.
   - It has an assertion for each claim under the record's observations that a program can
     check. A claim you leave out goes in `not_covered`.
   - It fails on the current code, and its failure message shows the stated reason. A failure
     in setup or in an unrelated assertion demonstrates nothing.
   - It carries a control: the same setup driven in a way that works today, which passes. The
     control is what shows that the failure is the defect and not the fixture.
   - It can pass. Say what the software would have to do for every assertion to hold. A test
     that would be skipped once the defect is fixed, or that no fix could satisfy, is not a
     regression test.
   - It runs the real code path. Justify every mock.
   - It follows the owning repository's own rules for tests: where they go, how they are named
     and registered, what they log. It passes the repository's own format and lint checks.
   - It is named for the property it protects, not for the issue, and it sits where the owning
     repository keeps tests of that kind.
   - Run that one test. Do not run the whole suite.
6. **Keep the test, at once.** As soon as it has failed once for the stated reason, commit it,
   and tidy it afterwards. The commit follows the owning repository's rules for commit
   messages. Where the commit goes, in order of preference:
   1. in the suite, as an expected failure, when the test framework has a marker that keeps
      the assertion and reports an unexpected pass. Never a skip, and never a marker that
      inverts the assertion;
   2. on a branch of the owning repository that holds the test and nothing else, one commit on
      top of the landing branch, named `provisional/<property>`;
   3. as a patch in the issue, with the commit it applies to, when you may not write to the
      owning repository.

   Before any push, check for yourself whether the public can read the repository. In a public
   repository, the test, the branch name and the commit message say nothing of a private
   tracker, a private specification or the issue. A test that demonstrates a security weakness
   never goes to a public repository: it is kept as the patch, in a tracker that is private
   (`guides/Provisional-Issues.md`, "Where the failing test lives").

7. **Record it.** If the tracker above says you may write to it, update the issue yourself, as
   the project's filing guide spells it: fill in its confirmation section (the test's
   repository and path, the commit it ran at, the command, the platform, the toolchain and its
   version, the failing output, and what the test does not cover), correct anything in the
   record the test showed to be wrong, and move its status from provisional to open. Push at
   once. If you may not write there, return all of that in your answer.

Do not fix the defect. Do not weaken, skip or delete any existing test. Do not edit
specifications or plans. If the behaviour turns out to be correct, do not close the issue
yourself: report `BEHAVIOUR_CORRECT` with what you tried.

## Outcomes

| `outcome`           | Means                                                                                                    |
| ------------------- | -------------------------------------------------------------------------------------------------------- |
| `CONFIRMED`         | The test fails on the current code for the stated reason, and it is kept where step 6 says               |
| `BEHAVIOUR_CORRECT` | A test that would have shown the defect ran and passed. Say what you tried and why it should have failed |
| `DEFECT_GONE`       | The cited text or code has changed and the defect is no longer there                                     |
| `NEEDS_DECISION`    | No test can be written until the owner chooses which statement governs                                   |
| `COULD_NOT_RUN`     | The test could not be built or run here. The finding is neither confirmed nor refuted                    |

## Required output

Answer with a single JSON object and nothing else:

```json
{
  "outcome": "CONFIRMED",
  "test": {
    "repository": "",
    "path": "",
    "home": "branch",
    "branch": "",
    "commit": "",
    "base_commit": "",
    "sibling_commits": "",
    "command": "",
    "platform": "",
    "toolchain": ""
  },
  "failing_output": "<the lines that show the stated reason>",
  "not_covered": ["<a claim in the record the test does not assert>"],
  "record_corrections": ["<what the test showed the record to have wrong>"],
  "side_findings": ["<anything else you measured that bears on the fix>"],
  "record_lacked": ["<what you had to work out that the record should have said>"],
  "passes_when": "<what the software would have to do for every assertion to hold>",
  "expectation_proposed": false,
  "tracker_updated": false,
  "blocked_by": "",
  "question": "",
  "patch": ""
}
```

`home` is `expected-failure`, `branch` or `patch`. `sibling_commits` names the commit of each
other repository the test was built against. `patch` carries the whole test as a patch
when `home` is `patch`, and is empty otherwise. `blocked_by` is filled for `COULD_NOT_RUN`, and
`question` for `NEEDS_DECISION`. `record_lacked` may be empty. It is read as a measure of the
record, not of you.
