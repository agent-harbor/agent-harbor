# New questions (re057)

No entry in `questions/index.tsv` covers these. They come from findings recorded `awaiting-decision` in `resolutions.json`.

## new:1 Split-package postinstall: stage a whole verified version, or merge in place with per-file renames and a completion marker?

- Project: agent-harbor. Finding: `cov-agent-harbor-tests-native-linux-package-upgrade` / "interrupted staging can leave an unrecoverable apparently complete version" (r3ap-b23 F1).
- Record: `issues/2026-11-29-the-nfpm-postinstall-copies-split-package-files-into-an-existing-version-without-staging-or-verification-so-a-truncated-copy-is-never-replaced.org` (open, `db0670dd61`).

**Question.** The nFPM postinstall copies split-package files straight into an existing installed version. A copy cut short by an interrupt leaves a truncated file that a rerun never replaces, while `specs/Packaging.md` § Activation Procedure requires staging, verification and an atomic rename. Which shape should every split package's hook take, and what happens to a version that is already current?

**Options** (from the record's "Suggested direction"):

1. **Stage a complete candidate.** Each hook builds the whole version (existing files plus its own package source) in `.staging/`, checks it against a per-package content manifest, and renames it into place only while the version is not current. It is simple to verify, but it needs a rule for a version that is current and in use.
2. **Merge in place, safely.** Write each file to a temporary name and rename it, then write a per-package completion marker carrying the manifest's hashes last. A rerun replaces any file whose hash does not match, and activation refuses a version that lacks a valid marker. Correct live files are left untouched.

Either way, `AI-Tools-Upgrade-Test-Design.md` changes "Existing files ... are left in place" to "correct existing files are left in place".

**Report (r3ap-b23, Proposed amendments):**

> **F1**, `specs/Packaging.md` § Activation Procedure and `AI-Tools-Upgrade-Test-Design.md` § Required Activation Behavior. Each split package's hook should either stage a complete, verified candidate and rename it, or write per-file temporaries plus a per-package completion marker carrying manifest hashes, so that a rerun replaces mismatched files. The test-design sentence would then read "correct existing files are left in place". I did not apply it because picking between the two shapes, and deciding what happens to a version that is already current, is the packaging owner's design call. The F1 record is the gap record.

## new:2 History partitions: qualify by the forge server's host, which renames existing Enterprise/self-managed partitions and grants?

- Project: agent-harbor. Finding: `cov-agent-harbor-docs-guides` / "partition identities omit the server that issued the account id" (r3ap-batch-001 F8).
- Record: `issues/2026-11-29-a-history-partition-is-named-without-the-forge-server-so-accounts-on-two-github-enterprise-or-gitlab-servers-with-one-user-id-share-it.org` (open, `aafb6ec6e`).

**Question.** SDS9 names a history partition `<platform>:<provider account id>`, but each account may set its own `api-base`. Two GitHub Enterprise or self-managed GitLab servers that issue the same user id therefore share one partition. Should the partition carry the server's host when it is not the platform's public one? Doing so renames the partitions and grants of everyone on such servers.

**Options:**

1. **Qualify by server authority** (`github:<host>:<id>` off the public host, as `ah-vcs-activity` already writes). Partitions on public servers keep their names. Partitions on Enterprise or self-managed servers migrate and their grants are re-issued. An account whose `api-base` host changes starts a new partition.
2. **Key by an immutable connection id.** This avoids the rename when a host moves, but the key becomes a label the user can split, which § SDS9 rules out.
3. **Keep `<platform>:<id>`** and state that one partition per platform is assumed, which rules out two servers of one platform.

**Report (r3ap-batch-001, Proposed amendments):**

> **F8**, `specs/Sensitive-Data-Sources.md` SDS9 and the guide: qualify a partition by the server's authority off the platform's public host (`github:<host>:<id>`), as `ah-vcs-activity` does. It is not made because it renames partitions and grants for anyone on Enterprise. That migration is a design decision. The gap record is the F8 issue.
