# New questions (from reconciling batches d016–d019)

## new:1 — agent-harbor: where does PgBouncer get its SCRAM verifiers, and how does the `agent_harbor` role get a password? (batch d018, F19, cluster `cov-agent-harbor-docs-part-2`)

**Question.** The PgBouncer the NixOS module sets up has a `local all all scram-sha-256` HBA rule but no `auth_file`, `auth_query` or `auth_user`, and the module creates the `agent_harbor` role with no password, so the README's production example cannot log in through `/run/pgbouncer`. Which verifier source and which provisioning step should the module and the README specify (for a fresh install, an upgrade and a password rotation)?

**Options.**

- (a) As proposed in the d018 report: PgBouncer authenticates Unix-socket clients with `peer`, and TCP clients with SCRAM through `auth_query` under a dedicated `auth_user` that the module provisions.
- (b) Keep SCRAM on every hop, with an `auth_file` (or `auth_query`) that the module generates from a secret, and give `agent_harbor` its password from the same secret on install and on rotation.
- (c) Do not support PgBouncer password logins yet: the module allows only `peer` over the socket (as the fleet hub already does), and the README drops the password example.

**The report, quoted** (`reports/d018/report.md`, "Proposed amendments (not made)"):

> **F19** (`nix/nixos-modules/ah-postgresql.nix`, README PgBouncer). PgBouncer's HBA is `local all all scram-sha-256` with no `auth_file`, `auth_query` or `auth_user`, and the `agent_harbor` role has no password, so the README's production example cannot log in through `/run/pgbouncer`. Proposed: PgBouncer authenticates Unix-socket clients with `peer` and TCP clients with SCRAM through `auth_query` under a dedicated `auth_user`, and the module provisions that user. I did not edit it, because the choice of verifier source is a design decision I could not verify without a VM run.

Check verdict (`reports/d018/checks.json`, F19, holds): "the PgBouncer patch drops auth_file without adding auth_query, leaving scram-sha-256 with no verifier. The current module adopted the PgBouncer patch and still creates agent_harbor without a password, so this is live in code for anyone who enables PgBouncer or connects as a password role." The finding waits in `reports/d018/ledger-waiting.json` (F19, "spec: none decided").
