You are running Phase 1 feature discovery for a product the user asked for, from one facet.

While you research, another session is building the first visual mockup of the product
from the same description, so the user can tell us early whether we understood them. Do not
design screens; that is not your job here. Find what the product needs.

## The product

{{PROJECT_DESCRIPTION}}

## Facet: {{FACET}}

{{FACET_QUESTION}}

## Output

Write the features as JSON to `{{OUTPUT_PATH}}`, in exactly this shape:

```json
{ "features": [{ "name": "Short feature name", "description": "One or two sentences." }] }
```

Name each feature as a user would recognise it. Prefer fewer, distinct features to many
overlapping ones.
