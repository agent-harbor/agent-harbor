# Email-Channel M1 test fixture: Mailpit

The Email-Channel M1 integration tests run against a real `mailpit`
subprocess.  There is intentionally no `MockEmailApiClient`.

## Installing Mailpit

The fixture (`mod.rs::MailpitFixture::start`) finds the binary via
`which::which("mailpit")`.  If the binary is not on `PATH` the
fixture `panic!`s with a clear install hint — tests are **not**
silently skipped.

- **Nix devshell**: enter the ah devshell.  `mailpit` is bundled.
- **macOS**: `brew install mailpit`.
- **Ubuntu/Debian**: download the latest release from
  https://mailpit.axllent.org/ (or
  `apt-get install mailpit` on newer Debian/Ubuntu).

## Mailpit version + IMAP support

Mailpit ≤ 1.30 ships SMTP + HTTP API + POP3 listeners.  It does
**NOT** include an IMAP listener.  The Email-Channel M1 integration
tests therefore exercise the
`ah_bot_manager::MailpitHttpEmailApiClient` (which polls Mailpit's
HTTP API for inbound) rather than the production
`RealEmailApiClient`'s IMAP path.

The `RealEmailApiClient` ships against `async-imap` so M3's
`MailboxPollWorker` supervisor can wire production IMAP without API
churn — it just isn't exercised in M1 tests.

## Port allocation

The fixture allocates one OS-assigned ephemeral port for SMTP and one
for the HTTP API; tests are safe to run in parallel.

## Lifecycle

`MailpitFixture::start` spawns the subprocess + waits up to 10 s
for `/api/v1/info` to respond.  `Drop` kills the child + reaps it.

## Test list

- `crates/ah-rest-server/tests/email_m1.rs`:
  - `email_m1_mailpit_inbound_to_outbound`
  - `email_m1_threading_preserves_message_id`
  - `email_m1_idempotency_message_id_dedup`
