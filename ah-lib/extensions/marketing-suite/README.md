# marketing-suite — Agent Harbor Extension

The built-in Marketing, Growth & CRM department preset
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Department Preset Bundles"). `--with marketing-suite` enables three marketing
connectors and the practice they serve at once:

- `hubspot-crm` — contacts, companies, deals and pipeline summaries; deal stage
  changes and notes proposed under `publication.approve`;
- `google-analytics-search-console` — GA4 reports and Search Console search
  analytics with CTR regression detection (read-only);
- `cms-social-publisher` — posts and engagement on WordPress.com, Webflow, X
  and LinkedIn, local previews; live publication proposed;
- `marketing-operations` — the practice whose loop the connector skills are
  steps of.

`salesforce-crm` is not part of the preset; enable it with
`--with salesforce-crm`.

```sh
ah codex --with marketing-suite "Audit Search Console CTR regressions and draft a blog update"
```

## Current limits

- A launch with this preset is refused while the credentials of `hubspot-crm`
  and `cms-social-publisher` would reach the sandbox in cleartext (credential
  brokering, milestone M7d). Removing one with `--without` does not help: a
  preset whose member was removed is refused.
