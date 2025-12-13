---
title: Dependency Hygiene Reviewer
status: Draft
last_updated: 2025-12-13
blocking: warn
---

# Dependency Hygiene Reviewer

Reviews dependency-related changes for supply chain risks, version inconsistencies, and package hallucinations. This is a **warning-level** review stream that can escalate to blocking for severe supply chain risks.

## Rationale

LLM-generated code can introduce "package hallucinations"—references to packages that don't exist or are typo-squatted variants of legitimate packages. This is a documented supply-chain attack vector in AI-assisted development.

**References:**

- [Importing Phantoms: LLM Package Hallucination Vulnerabilities](https://arxiv.org/html/2501.19012v1)

## Prompt

```
TOPIC: DEPENDENCIES & SUPPLY CHAIN

Review all dependency-related changes including:
- Package manifests (package.json, Cargo.toml, pyproject.toml, go.mod, etc.)
- Lockfiles (package-lock.json, Cargo.lock, poetry.lock, go.sum, etc.)
- Build scripts and CI configurations
- Container images and base image references

CHECKLIST - Flag issues in these areas:

1. VERSION DRIFT / INCONSISTENCY
   - Same library referenced via multiple versions
   - Conflicting feature flags or optional dependencies
   - Lockfile not updated after manifest changes
   - Version constraints that allow incompatible upgrades

2. UNPINNED OR FLOATING VERSIONS
   - "latest" tags in container images
   - Missing version pins (e.g., `*`, `^` with no upper bound)
   - Lockfile missing or not committed

3. NEW DEPENDENCIES
   - New dependencies without clear justification in PR/commit
   - Unusually large transitive dependency trees
   - Dependencies with few maintainers or downloads
   - Dependencies with known vulnerabilities

4. RISKY INSTALL PATTERNS
   - curl | bash installation scripts
   - postinstall scripts that download additional code
   - New package registries or mirrors
   - Sudo/elevated permissions during install

5. PACKAGE HALLUCINATIONS
   - Newly referenced packages that might not exist
   - Packages with names suspiciously similar to popular packages (typosquatting)
   - Packages with very recent creation dates and no community adoption
   - Import statements for packages not in the manifest

OUTPUT RULES:

- For version drift/inconsistency → Propose the smallest change that restores consistency (single source of truth, workspace-level pin)

- For new dependencies → Request justification if not obvious from the change context

- For risky patterns → FAIL if actively dangerous; WARN if potentially problematic

- For suspected hallucinations → FAIL and require verification that the package exists and is the intended one

- If suggesting upgrades → Require compatibility notes or test evidence

VERIFICATION STEPS (for hallucination checks):
- Note packages you cannot verify exist
- Flag packages where the name differs slightly from well-known packages
- Flag packages imported but not declared in manifests
```

## Example Output

```markdown
## Verdict

`warn`

## Warnings (warn)

- [SEVERITY: medium] **package.json:34** - New dependency without lockfile update
  - Evidence: Added `"lodash": "^4.17.0"` but package-lock.json unchanged
  - Suggestion: Run `npm install` to update lockfile

- [SEVERITY: medium] **Cargo.toml:12** - Version inconsistency
  - Evidence: `serde = "1.0"` here but `serde = "1.0.193"` in workspace Cargo.toml
  - Suggestion: Use workspace inheritance: `serde.workspace = true`

## Blocking Issues (fail)

- [SEVERITY: high] **requirements.txt:8** - Suspected package hallucination
  - Evidence: `reqeusts==2.31.0` - typo of `requests`?
  - Risk: Typosquatted package could contain malicious code
  - Fix: Verify package name and correct to `requests==2.31.0`

## Questions / Required Follow-ups

- Question about **src/utils/colors.rs:3**: `use chroma_rs::*;` - is `chroma-rs` an intended dependency? Not found in Cargo.toml.
```

## Configuration

```toml
[code_review.dependencies]
enabled = true
blocking = false  # Escalates to blocking for hallucinations/supply chain risks
model = "haiku"
timeout = "5m"

# Known trusted registries
trusted_registries = [
  "crates.io",
  "npmjs.com",
  "pypi.org",
]

# Packages to always flag for review
review_required_packages = [
  "node-gyp",
  "esbuild",
]
```
