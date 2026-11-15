# legal-suite — Agent Harbor Extension

The built-in Legal & Knowledge department preset
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Department Preset Bundles"). `--with legal-suite` enables the three Legal,
Ops & Knowledge connectors at once:

- `docusign-pandadoc-legal` — contract intake and clause diffs
  (read-only);
- `google-workspace-docs` — Drive, Google Docs as Markdown and Sheets
  (read-only);
- `notion-knowledge` — Notion pages and databases mirrored into the
  workspace (read-only).

```sh
ah claude --with legal-suite "Review this week's MSA intake against our commercial terms"
```
