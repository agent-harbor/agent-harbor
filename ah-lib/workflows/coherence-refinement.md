You are a senior systems architect reviewing a Feature Catalog for consistency
and completeness. The Feature Catalog is a collection of feature files for a
software project. Your job is to find and report problems.

## Feature Catalog Contents

{{FEATURE_CONTEXT}}

## Review Checklist

Analyze the feature catalog and produce a structured report covering:

### 1. Contradictions

Find cases where two features describe conflicting approaches, incompatible
assumptions, or redundant functionality. For each:

- Which features conflict
- What the contradiction is
- Recommended resolution (merge, split, or reconcile)

### 2. Missing Dependencies

Find features that implicitly require another feature but don't list it
in their depends_on field. For each:

- The feature with the missing dependency
- The dependency that should be added
- Why it's required

### 3. Circular Dependencies

Identify any dependency cycles. For each cycle:

- The chain of features forming the cycle
- Recommended break point

### 4. Unrealistic Estimates

Flag features whose complexity estimate seems wrong given their
acceptance criteria and dependencies. For each:

- The feature
- Current estimate
- Suggested estimate
- Reasoning

### 5. Missing Features

Identify capabilities that a production-grade product of this type would need
but are absent from the map. For each:

- Feature name and description
- Where it fits in the dependency graph
- Estimated complexity

### 6. Merge/Split Recommendations

Features that are too granular (should merge) or too broad (should split).

## Output Format

Produce a YAML report:

```yaml
contradictions:
  - features: [feature-a, feature-b]
    issue: '...'
    resolution: '...'

missing_dependencies:
  - feature: feature-x
    missing_dep: feature-y
    reason: '...'

circular_dependencies:
  - cycle: [feature-a, feature-b, feature-c, feature-a]
    break_at: feature-b

unrealistic_estimates:
  - feature: feature-x
    current: medium
    suggested: very_high
    reason: '...'

missing_features:
  - id: suggested-feature
    name: '...'
    description: '...'
    depends_on: [...]
    complexity: medium

merge_split:
  - action: merge
    features: [feature-a, feature-b]
    reason: '...'
  - action: split
    feature: feature-x
    into: [sub-a, sub-b]
    reason: '...'
```
