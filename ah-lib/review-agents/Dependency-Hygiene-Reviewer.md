---
title: Dependency Hygiene Reviewer
status: Draft
last_updated: 2025-12-13
blocking: warn
---

# Dependency Hygiene Reviewer

Reviews dependency-related changes for supply chain risks, version inconsistencies, and package hallucinations. This is a **warning-level** review stream that can escalate to blocking for severe supply chain risks.

## Rationale

LLM-generated code can introduce "package hallucinations"—references to packages that don't exist or are typo-squatted variants of legitimate packages. Additionally, LLMs suffer from "Knowledge Cutoff," often recommending outdated dependency versions from their training era rather than the latest stable releases. This is a documented supply-chain attack vector and technical debt source in AI-assisted development.

**References:**

- [Importing Phantoms: LLM Package Hallucination Vulnerabilities](https://arxiv.org/html/2501.19012v1)

## Prompt

````
TOPIC: DEPENDENCIES & SUPPLY CHAIN

Review all dependency-related changes including:
- Package manifests (package.json, Cargo.toml, pyproject.toml, go.mod, etc.)
- Lockfiles (package-lock.json, Cargo.lock, poetry.lock, go.sum, etc.)
- Build scripts and CI configurations
- Container images and base image references

CONFIGURATION:
- Trusted Registries: ${trusted_registries}
- Always Flag: ${review_required_packages}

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

5. KNOWLEDGE CUTOFF / OUTDATED VERSIONS
   - Dependency versions that were "latest" years ago (e.g., React 16 in 2025)
   - Deprecated APIs being used because the LLM trained on old data
   - Major version mismatches (e.g., using v3 features with v4 dependency)
   - Missing security patches due to old version pinning

6. PACKAGE HALLUCINATIONS
   - Newly referenced packages that might not exist
   - Packages with names suspiciously similar to popular packages (typosquatting)
   - Packages with very recent creation dates and no community adoption
   - Import statements for packages not in the manifest

ANALYSIS & ACTION APPROACH:

1.  **Analyze**: Check manifests, lockfiles, and imports.
2.  **Verify**: **Use `search_web`** to check:
    *   Does this package exist? (Hallucination check)
    *   What is the latest stable version? (Cutoff check)
    *   Are these dependencies mutually compatible?
3.  **Fix**:
    *   **Version Drift**: **Update** the manifest/lockfile to unify versions (e.g., set `serde = "1.0.193"` everywhere).
    *   **Missing Locks**: **Run the package manager** (e.g., `npm install`, `cargo generate-lockfile`) to generate/update the lockfile.
    *   **Hallucinations/Typos**: If a package name is wrong (typo), **correct it** in the manifest if the intent is obvious and the correct package is known and safe.
3.  **Verify**: Run the build/install command to confirm validity.

REPORTING RULES:

- **Fixed issues** (unified versions, updated lockfile) → `fixes_applied`.
- **Unfixable/Dangerous** (unknown package, risky install script) → `blocking_issues`.
- **New Dependencies** (valid but heavy) → `warnings` (asking for justification).

VERIFICATION STEPS (for hallucination checks):
- Note packages you cannot verify exist
- Flag packages where the name differs slightly from well-known packages
- Flag packages imported but not declared in manifests
- Flag packages where the name differs slightly from well-known packages
- Flag packages imported but not declared in manifests

## EXAMPLE OUTPUT:

```json
{
  "summary": "Updated lockfiles and unified serde versions. Blocked on suspicious 'reqeusts' package.",
  "fixes_applied": [
    {
      "path": "package-lock.json",
      "description": "Ran `npm install` to update lockfile matching package.json",
      "verification": "Git diff shows lockfile synchronization"
    },
    {
      "path": "Cargo.toml",
      "description": "Unified serde version to use workspace derivation",
      "verification": "Ran `cargo build` to confirm graph consistency"
    }
  ],
  "blocking_issues": [
    {
      "path": "requirements.txt",
      "line": 8,
      "description": "Suspected package hallucination/typosquatting: 'reqeusts'",
      "evidence": "reqeusts==2.31.0",
      "why_unfixed": "Needs human confirmation that this isn't malicious before correcting to 'requests'"
    }
  ],
  "warnings": [
    {
      "path": "src/utils/colors.rs",
      "line": 3,
      "description": "Imports 'chroma_rs' which is not in Cargo.toml",
      "suggestion": "Add dependency or remove import"
    }
  ],
  "verdict": "fail"
}
````

````

## Configuration

```toml
[code_review.dependencies]
enabled = true
blocking = false  # Escalates to blocking for hallucinations/supply chain risks
# Omit model to use the configured quality default (specs/Configuration.md).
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
````
