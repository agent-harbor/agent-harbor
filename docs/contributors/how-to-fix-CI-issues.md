# How to Fix CI Issues

This guide provides a systematic approach for debugging and fixing CI failures. Follow these steps to efficiently identify and resolve issues.

## General Workflow

1. **Identify the failing job(s)** - Check which CI job failed
2. **Get the logs** - Retrieve and analyze error messages
3. **Reproduce locally** - Run the same checks locally when possible
4. **Fix and push** - Apply fixes, commit, and push
5. **Monitor** - Watch the new CI run and iterate if needed

## Checking CI Status

### Using the `gh` CLI

```bash
# List recent workflow runs for your branch
gh api repos/OWNER/REPO/actions/runs \
  --jq '.workflow_runs | map(select(.head_branch == "YOUR-BRANCH")) | .[:3] | .[] | "\(.id) | \(.name) | \(.status) | \(.conclusion // "running")"'

# Check status of a specific run
gh api repos/OWNER/REPO/actions/runs/RUN_ID \
  --jq '"\(.status) | \(.conclusion // "running")"'

# List all jobs in a run
gh api repos/OWNER/REPO/actions/runs/RUN_ID/jobs \
  --jq '.jobs[] | "\(.name) | \(.status) | \(.conclusion // "running")"'

# Get logs for a specific job
gh api repos/OWNER/REPO/actions/jobs/JOB_ID/logs
```

### Filtering Error Messages from Logs

```bash
# Get error-related lines from job logs
gh api repos/OWNER/REPO/actions/jobs/JOB_ID/logs 2>&1 | \
  grep -E "(error|Error|failed|Failed|✖)" | head -30
```

## Common CI Failures and Fixes

### 1. Pre-commit / Lint Failures

**Symptoms**: The `lint` job fails with formatting or style errors.

**Solution**:

```bash
# Run prek locally to see and fix issues
prek run --all-files

# Or run a specific hook
prek run cspell        # Spell checking
prek run shfmt         # Shell formatting
prek run rustfmt       # Rust formatting

# Stage the auto-fixed files and commit
git add -A
git commit -m "style(scope): Apply pre-commit formatting fixes"
```

**Key insight**: Many pre-commit hooks auto-fix issues. Run them locally, review the changes, then commit.

### 2. Commitlint Failures

**Symptoms**: The `commitlint` job fails with messages like:

- `scope may not be empty [scope-empty]`
- `type may not be empty [type-empty]`
- `subject may not be empty [subject-empty]`

**Solution**: Ensure all commits follow the conventional commits format:

```
type(scope): description

[optional body]

[optional footer]
```

Valid types: `feat`, `fix`, `docs`, `style`, `refactor`, `test`, `chore`, `ci`, `perf`, `build`

**Fixing commit messages**:

```bash
# Amend the last commit (if not pushed)
git commit --amend -m "type(scope): description"

# For commits already pushed, you may need to squash
git reset --soft HEAD~N  # Reset last N commits
git commit -m "type(scope): proper description"
git push --force-with-lease
```

### 3. Workflow Permission Errors

**Symptoms**: Job fails with "Repository not found" or similar access errors during checkout.

**Common cause**: Missing permissions in the workflow job definition.

**Solution**: Add required permissions to the job:

```yaml
jobs:
  your-job:
    permissions:
      contents: read # Required for checkout
      pull-requests: write # Required for PR comments
      # Add other permissions as needed
```

### 4. Test Failures

**Symptoms**: Test jobs fail with assertion errors or timeouts.

**Solution**:

```bash
# Run the specific failing test locally
just test-rust-single test_name

# Run the full test suite
just test-rust
```

**Key insight**: Always use `just test-*` targets which have proper timeouts and environment setup.

### 5. Build Failures

**Symptoms**: Build or compilation errors in the build jobs.

**Solution**:

```bash
# Check if it builds locally
cargo build

# For Nix-related issues
nix develop  # Enter dev shell
nix build    # Build the package
```

### 6. Flaky Infrastructure Issues

**Symptoms**:

- "Repository not found" during submodule checkout (transient)
- "The runner has received a shutdown signal"
- "Unable to find current revision in submodule path"
- Timeouts or network errors that don't reproduce locally

**Solution**: These are infrastructure issues, not code problems. Retry by pushing an empty commit:

```bash
git commit --allow-empty -m "ci(workflow): Retry CI due to infrastructure issue

Previous run failed due to [describe the issue].
This is an infrastructure issue, not a code problem."

git push
```

**Key insight**: If the same code passed in a previous run and fails with infrastructure-related errors, it's likely a transient issue. Check the logs carefully to distinguish between code issues and infrastructure flakiness.

## Current CI Limitations

### No sudo / privileged operations

CI runners do not have `sudo` access. This means the FS snapshots daemon (`just start-ah-fs-snapshots-daemon`) cannot be started, which blocks any test that depends on ZFS/Btrfs snapshots, FUSE mounts, or AgentHarborFS functionality (see [FS-Snapshots-Overview](../../specs/Public/FS-Snapshots/FS-Snapshots-Overview.md)).

**Impact**: A significant number of tests that exercise filesystem snapshot providers, overlay mounts, or agent workspace isolation cannot run in CI.

**How to handle**: Tests that require the FS snapshots daemon or privileged filesystem operations must be skipped in CI using the `ci-skip-tracker` crate (see [how-to-skip-tests-in-CI](how-to-skip-tests-in-CI.md)):

```rust
use ci_skip_tracker::skip_in_ci;

#[test]
fn test_requiring_fs_snapshots() {
    skip_in_ci!("FS snapshots daemon requires sudo, unavailable in CI");
    // ...
}
```

This ensures the tests are transparently tracked and reported on PRs rather than silently failing or being permanently ignored.

## Iterative Debugging Process

When CI fails, follow this cycle:

```
┌─────────────────────────────────────────────────────────┐
│  1. Check CI status with gh api                         │
│     ↓                                                   │
│  2. Identify failing job(s)                             │
│     ↓                                                   │
│  3. Get job logs and find error messages                │
│     ↓                                                   │
│  4. Reproduce locally if possible                       │
│     ↓                                                   │
│  5. Apply fix                                           │
│     ↓                                                   │
│  6. Commit with proper conventional commit message      │
│     ↓                                                   │
│  7. Push changes                                        │
│     ↓                                                   │
│  8. Monitor new CI run                                  │
│     ↓                                                   │
│  9. If still failing, go back to step 1                 │
└─────────────────────────────────────────────────────────┘
```

## Tips for Efficient CI Debugging

1. **Run checks locally first**: Before pushing, run `prek run --all-files` and relevant tests locally.

2. **Read error messages carefully**: CI logs contain the exact error. Search for keywords like "error", "failed", "✖".

3. **Check permissions**: If a job fails during checkout or API calls, check the `permissions` block in the workflow.

4. **Squash commits if needed**: If commitlint fails due to malformed commit messages in the middle of a PR, consider squashing commits.

5. **Use `--force-with-lease`**: When force-pushing after rebasing or squashing, use `--force-with-lease` for safety.

6. **Monitor incrementally**: Don't wait for the entire CI to complete if you can see early failures. Fix them and push.

7. **Check workflow file syntax**: If a workflow itself fails to run, check the YAML syntax in `.github/workflows/`.

## GitHub CLI Authentication

If `gh` commands fail with authentication errors:

```bash
# Check auth status
gh auth status

# Re-authenticate (may require fine-grained PAT for some organizations)
gh auth login

# For organizations requiring fine-grained tokens:
# 1. Go to GitHub Settings > Developer settings > Personal access tokens > Fine-grained tokens
# 2. Create a new token with the required repository permissions
# 3. Run: gh auth login --with-token < token-file
```

## Quick Reference

| Issue                | Local Command                | What to Check                     |
| -------------------- | ---------------------------- | --------------------------------- |
| Lint failure         | `prek run --all-files`       | Formatting, spelling              |
| Commitlint failure   | Review commit messages       | `type(scope): description` format |
| Test failure         | `just test-rust-single NAME` | Test assertions, timeouts         |
| Build failure        | `cargo build`                | Compilation errors                |
| Permission error     | Check workflow YAML          | `permissions:` block              |
| Infrastructure/flaky | Push empty commit to retry   | Runner issues, network errors     |
