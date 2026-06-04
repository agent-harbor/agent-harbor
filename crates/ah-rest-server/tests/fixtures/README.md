# Test fixtures

Files in this directory are **test-only** material that ships with
`ah-rest-server`'s integration tests. They MUST NEVER be used in
production.

## `github_app_test_key.pem`

A fresh 2048-bit RSA private key generated via
`openssl genrsa -out github_app_test_key.pem 2048` and checked in as a
known-public test fixture. Adapter unit tests
(`crates/ah-bot-manager/src/adapters/github/tests.rs`) and the GitHub
M1 integration tests (`crates/ah-rest-server/tests/github_m1.rs`) load
this PEM to:

- Mint App-level JWTs (RS256) and verify them against the same key's
  public half, exercising `mint_app_jwt`.
- Stand in for the GitHub App's signing key in wiremock-served
  `POST /app/installations/{id}/access_tokens` flows.

Because this key is committed to the repo, it has zero confidentiality
guarantees and MUST be treated as compromised. Production GitHub Apps
use a separate, deployment-managed PEM written to
`/run/agent-harbor/github-app.pem` via the AH infra repo's age-encrypted
secrets pipeline (see `specs/Public/GitHub-Channel.milestones.org` §M3
"Production Cutover Runbook").

## `github_app_test_pubkey.pem`

The matching RSA public key, extracted via
`openssl rsa -in github_app_test_key.pem -pubout -out github_app_test_pubkey.pem`.
The adapter unit test for JWT signing decodes the signed token against
this public PEM (jsonwebtoken's `DecodingKey::from_rsa_pem` accepts only
public-key PEMs, so we ship both halves).
