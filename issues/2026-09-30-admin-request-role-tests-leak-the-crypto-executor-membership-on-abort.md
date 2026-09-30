# Admin request-role PostgreSQL tests: no release on abort, and a 5 s resolver deadline under parallel load

|             |                                       |
| ----------- | ------------------------------------- |
| Status      | open                                  |
| Recorded    | 2026-09-30                            |
| Observed in | agent-harbor @ e3726eb6a              |
| Area        | ah-admin-api PostgreSQL test fixtures |

## Observed

Run six ways in parallel against one ephemeral cluster, the `ah-admin-api`
request-role suites (`src/request_role_pg_tests.rs`,
`tests/hosted_portal_pg.rs`) fail intermittently; the lib suite reports
`a permanent resolver role-switch rejection retried until the test deadline`.
That was 16 of 48 runs at the Batch 11b base and 10 of 48 with the change. Run
one at a time, they pass.

Two fixture weaknesses combine:

- The fixtures enroll a per-test owner in the cluster-global
  `ah_crypto_executor` role. A test that aborts (panic or timeout) does not
  release that membership, and nothing guards the release. The shared crypto
  executor then carries a stale member into the next test.
- The credential-resolver check `connect_rejected_resolver`
  (`request_role_pg_tests.rs`) wraps `HostedApiKeyCredentialResolver::connect`
  in a 5-second `tokio::time::timeout`. Under six-way load, a transient
  role-switch rejection can outlast it and gets reported as permanent.

## Expected

Not specified. Proposed: a fixture always releases its crypto-executor
membership, including on panic or abort. The hosted-RLS fixtures already have a
guard for this; see
`aborted_hosted_rls_fixture_does_not_poison_the_shared_crypto_executor`. The
resolver deadline tells a transient rejection from a permanent one by its cause,
not by wall-clock time under load.

## Evidence

1. Pre-build: `cargo nextest run -p ah-admin-api --profile single --no-run --lib --test hosted_portal_pg`.
2. Launch six concurrent `cargo nextest run -p ah-admin-api --profile single --lib --test hosted_portal_pg`
   against one `scripts/with-ephemeral-postgres.sh` cluster, for 8 rounds.
3. Count runs that fail with the role-switch message.

The counts were measured during the Batch 11b review by interleaved base/new
A/B blocks.

## Related

This is a test-harness defect, not a product defect. Tracked in
Hosted-Tenant-Isolation.milestones.org M9. No existing record found.
