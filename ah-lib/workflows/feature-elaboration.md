You are elaborating a feature for an automated project planning system.

## Feature to Elaborate

{{FEATURE_CONTEXT}}

## Project Context

This feature is part of: {{PROJECT_DESCRIPTION}}

## Your Task

1. Expand the description to 2-3 paragraphs covering:
   - What this feature does from the user's perspective
   - Key technical considerations for implementation
   - How it interacts with dependent features

2. Refine the acceptance criteria:
   - Ensure each criterion is objectively testable
   - Add criteria for edge cases and error handling
   - Aim for 5-10 criteria total

3. Identify any MISSING dependencies:
   - Does this feature implicitly require another feature not listed in depends_on?
   - Does it require infrastructure (e.g., database, message queue) not yet in the map?

4. Identify any NEW features that should be added to the map:
   - Sub-features that are complex enough to warrant their own entry
   - Infrastructure features discovered during elaboration

5. Refine the complexity estimate based on your deeper analysis.

## Output Format

Produce updated YAML for this feature, plus a list of suggested new features:

```yaml
updated_feature:
  id: <feature_id>
  name: '...'
  description: |
    Expanded description...
  complexity: medium
  depends_on: [dep1, dep2, ...]
  acceptance_criteria:
    - '...'

new_features:
  - id: new-feature-id
    name: '...'
    description: '...'
    complexity: medium
    depends_on: [...]
    acceptance_criteria:
      - '...'

missing_dependencies:
  - 'Feature X implicitly requires Feature Y because...'
```
