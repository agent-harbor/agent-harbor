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

```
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

OUTPUT RULES:

- Needless compatibility → WARN, or FAIL if it adds material complexity

- Breaking changes without justification → WARN

- Breaking changes that ARE intentional → note and verify docs/tests updated

- If unsure whether compatibility is needed → ask in Questions section
```

## Example Output

````markdown
## Verdict

`warn`

## Warnings (warn)

- [SEVERITY: medium] **src/api/v1/mod.rs** - Unnecessary v1/v2 split
  - Evidence: Both `/api/v1/tasks` and `/api/v2/tasks` exist
  - Issue: Product not shipped; v1 has no consumers
  - Suggestion: Remove v1, use only current API structure
  - Impact: ~200 lines of duplicated handlers can be removed

- [SEVERITY: low] **src/config/mod.rs:34** - Deprecated config format support
  - Evidence:
    ```rust
    // Support old YAML format for compatibility
    if path.extension() == Some("yml") {
        return parse_legacy_yaml(path);
    }
    ```
  - Issue: No shipped version uses this format
  - Suggestion: Remove legacy parser, use only current format

## Suggestions (non-blocking)

- **Cargo.toml:3** - Consider 0.x version for pre-release
  - Evidence: `version = "1.0.0"` but product not shipped
  - Rationale: Semver 0.x signals API instability to any early adopters
  - Note: Optional, but conventional for pre-release software

## Questions / Required Follow-ups

- Question about **src/protocol/handshake.rs:67**: The version negotiation supports v1-v3. Are there deployed clients using v1/v2, or can we simplify to v3 only?

## Summary

2 warnings about unnecessary compatibility code that should be removed to reduce maintenance burden. No blocking issues.
````

## Configuration

```toml
[code_review.compatibility]
enabled = true
blocking = false
model = "haiku"
timeout = "5m"

# Indicate whether product is shipped
product_shipped = false

# Paths known to have external consumers (exempt from "remove compat" suggestions)
stable_paths = [
  # "src/api/public/",  # Uncomment when we have public API
]

# Patterns suggesting unnecessary compat code
compat_patterns = [
  "legacy",
  "deprecated",
  "compat",
  "v1.*v2",
  "old_format",
  "backward",
]
```
