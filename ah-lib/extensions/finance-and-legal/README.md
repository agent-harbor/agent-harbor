# Finance and Legal Department

<!-- cspell:words quickbooks xero brex pandadoc -->

A Workspace Template for one CFO / general-counsel lead who governs double-entry
ledger reconciliation, cloud and LLM token unit economics, vendor invoices, and
MSA/DPA redlining against versioned playbooks. Payments are held at the
`spend.approve` gate and counterparty responses and filings at the
`legal.approve` gate.

Apply it with `ah workspace init --template finance-and-legal`.

- **Role:** `finance_legal_owner` holds `spend.approve`, `legal.approve`,
  `task.create`, and `task.steer`.
- **Heartbeats:** `daily-ledger-and-token-reconciliation`,
  `weekly-msa-dpa-redline-triage`, `monthly-close-and-compliance-pack`.
- **Options:** `monthly_spend_cap_usd`.
- **Recommended connectors (`--with`):** `stripe-finance`,
  `quickbooks-accounting`, `xero-accounting`, `mercury-brex-treasury`,
  `docusign-pandadoc-legal`, `google-workspace-docs`.
