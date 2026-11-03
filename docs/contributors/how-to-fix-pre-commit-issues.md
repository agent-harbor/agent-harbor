# How to Fix Pre-commit Issues

This guide explains how to address common pre-commit hook failures, specifically focusing on cspell (spell checking) errors.

## How the git hooks are installed

The hooks are [prek](https://github.com/j178/prek) hooks configured in
`.pre-commit-config.yaml`, installed for the `pre-commit` and `pre-push`
stages. Entering the dev shell installs them (`nix/devshell.nix`), and
`just reinstall-pre-commit-hooks` reinstalls them; both run
`scripts/install-git-hooks.sh`.

Every hook is `language: system`: its tools (`python3`, `cargo`, `just`, ...)
come from the dev shell's PATH. A hook run outside the dev shell -- a terminal
without direnv, an IDE's git integration -- used to fail on the first missing
tool with prek's bare `No such file or directory (os error 2)`. The installer
therefore wraps each prek shim: outside the dev shell (`IN_NIX_SHELL` unset)
the hook re-executes itself once through `scripts/nix-env.sh`, marking the
re-entered run with `AH_GIT_HOOK_IN_DEV_SHELL=1` so it cannot recurse; inside
the dev shell it runs prek directly, as before. The first commit or push from
outside the shell pays for evaluating it (`nix develop`), and its banner is
printed with the hook output.

If the dev shell cannot be entered, the hook fails with
`could not enter the Agent Harbor dev shell` and the status of
`scripts/nix-env.sh`; fix `nix develop` in that checkout, or commit from inside
the shell. Do not bypass the hook with `--no-verify`.

On native Windows the hooks run prek directly on the PATH of the Reprobuild
environment, and when Reprobuild's hook dispatcher owns `pre-commit` the
installer only prepares prek's hook environments. A bare `prek install` replaces
the wrappers with prek's plain shims; the next dev-shell entry wraps them
again. `scripts/test_install_git_hooks.py` (`just test-git-hook-install`)
specifies the wrapper's behaviour.

If another hook manager has displaced the dispatcher (python `pre-commit
install` moves it to `pre-commit.legacy`), the installer puts it back on the
next dev-shell entry, prints `restored the Reprobuild dispatcher` or `kept the
Reprobuild dispatcher`, and chains prek as `pre-commit.repro-local`. Without
that, prek's own install would overwrite `.legacy` and every commit would fail
with pre-commit's "migration mode" error. When the installer instead says a hook
is not a pre-commit/prek shim, it has left that hook alone; run
`repro hooks ensure --vcs`. `nix build .#checks.<system>.git-hook-install-real-tools`
drives this with the real pre-commit and prek.

## cspell (Spell Checking) Issues

### Problem

Pre-commit fails with output like:

```
cspell --no-progress --cache --config .cspell.json --exclude .obsidian/** "**/*.md"
crates/some-file.md:17:76 - Unknown word (tmuxinator)
...
CSpell: Files checked: 190, Issues found: 148 in 26 files.
```

### Solution

1. **Check for spelling errors in your staged changes**:

   ```bash
   prek run cspell
   ```

   This runs cspell only on files that are staged for commit (the files you've added with `git add`).

2. **Review the errors** - distinguish between:
   - **Legitimate spelling mistakes**: Fix the actual text
   - **Technical terms/library names**: Add to `.cspell.json` dictionary
   - **Code references**: Add acronyms, function names, etc.

3. **Add missing words to `.cspell.json`**:
   - Prefer `just allow-words newword anotherword` to add terms while keeping the list sorted (pass multiple words in one run; add `--dry-run` first if you want to preview the changes)
   - Alternatively, open `.cspell.json` (located in the repository root) and edit the `"words"` array directly, maintaining alphabetical order
   - Include technical terms, system constants, library names, and project-specific jargon

4. **Verify the fix**:

   ```bash
   prek run cspell
   ```

   Should show: `Issues found: 0 in 0 files`

5. **Commit the changes**:
   - Stage both the fixed files (if any text was corrected) and `.cspell.json`
   - Pre-commit should now pass

### Common Word Categories to Add

- **Technical terms**: `tmuxinator`, `envsubst`, `println`, `eprintln`
- **System constants**: `RTLD`, `EISDIR`, `ENOTDIR`, `sendmsg`, `recvmsg`
- **Code references**: `Lline`, `Ccolumn`, `behaviour`, `prioritisation`
- **Library/project names**: `Helicone`, `Multimodal`, `scanability`
- **External dependencies**: `termion`, `tuirs`, `textwrap`, `execv`

### Notes

- Words should be added in **alphabetical order** for maintainability
- Only add words that are genuinely correct for this codebase
- The `.cspell.json` file uses US English (`"language": "en-US"`)
- Vendor directories (like `vendor/codex/`) are external dependencies and their spelling issues are usually ignored
