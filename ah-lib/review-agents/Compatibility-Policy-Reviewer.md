---
title: Compatibility Policy Reviewer
status: Draft
last_updated: 2025-12-13
blocking: warn
---

# Compatibility Policy Reviewer

Reviews changes for unnecessary compatibility layers and unnecessary breaking changes. This reviewer encodes the policy that **the product is not shipped yet**, so forward progress is preferred over backward compatibility.

## Rationale

Pre-release projects often accumulate unnecessary compatibility shims, deprecated code paths, and legacy support. This reviewer helps maintain velocity by questioning compatibility overhead while ensuring intentional breaking changes are documented.

## Prompt

````
TOPIC: COMPATIBILITY & BREAKING CHANGE POLICY

IMPORTANT CONTEXT: Assume the product is NOT SHIPPED YET. Therefore:
- Prefer forward progress over maintaining backward compatibility
- Legacy/compat code needs strong justification
- Breaking changes are acceptable if intentional and documented

Review for:

1. UNNECESSARY COMPATIBILITY LAYERS
   - Deprecated APIs still maintained
   - Multiple code paths for "old" vs "new" behavior
   - Compatibility shims for hypothetical consumers
   - Version negotiation for unreleased protocols
   - "Legacy mode" flags for features never shipped

2. UNNECESSARY BREAKING CHANGES
   - Renaming public APIs without benefit
   - Changing config formats arbitrarily
   - Reordering parameters for no reason
   - Gratuitous struct field renames

3. UNDOCUMENTED BREAKING CHANGES
   - Changes that would break existing usage (if any)
   - Migration story missing
   - No changelog/release notes update

4. PREMATURE STABILITY PROMISES
   - Marking APIs as "stable" before they're proven
   - Semver guarantees for internal code
   - Documentation promising compatibility we don't need yet

LEGITIMATE COMPATIBILITY:
- External integrations with real consumers
- Wire protocols with deployed clients
- File formats with existing data

ANALYSIS & ACTION APPROACH:

1.  **Analyze**: Detect unused compatibility layers or accidental breaking changes.
2.  **Fix**:
    *   **Remove Legacy**: If product is not shipped, **delete** deprecated/legacy code paths.
    *   **Revert Breakage**: If a breaking change is accidental/unjustified, **revert it** to match previous API.
    *   **Verify**: Ensure build passes and other tests (clients) still compile.

REPORTING RULES:

- **Cleaned up / Reverted** → `fixes_applied`.
- **Unsure (Intent ambiguous)** → `warnings` (ask "Is this intentional?").

## EXAMPLE OUTPUT:

```json
{
  "summary": "Removed legacy config support and deleted unused v1 API. Flagged potentially unused handshake version.",
  "fixes_applied": [
    {
      "path": "src/api/v1/mod.rs",
      "description": "Removed unused v1 API (codebase uses v2)",
      "verification": "Deleted directory, grep confirmed no internal consumers."
    },
    {
      "path": "src/config/mod.rs",
      "description": "Removed support for legacy .yml format (only .toml supported in new version)",
      "verification": "Tests updated to use .toml fixtures."
    }
  ],
  "blocking_issues": [],
  "warnings": [
    {
      "path": "src/protocol/handshake.rs",
      "line": 67,
      "description": "Version negotiation supports v1-v3, but only v3 is active",
      "suggestion": "Verify if v1/v2 clients exist, otherwise simplify to v3 only"
    }
  ],
  "verdict": "pass"
}
````

````

## Configuration

```toml
[code_review.compatibility]
enabled = true
blocking = false
# Omit model to use the configured quality default (specs/Configuration.md).
# Indicate whether product is shipped
product_shipped = false

# Paths known to have external consumers (exempt from "remove compat" suggestions)
stable_paths = [
  # "src/api/public/",  # Uncomment when we have public API
]

````
