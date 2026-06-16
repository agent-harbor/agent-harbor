<!-- cspell:ignore openmls TreeKEM rewrap rewrapping rewraps rewrapped DEK DEKs KEK Argon Poly XChaCha Shamir HKDF decryptable -->

# Vault Group-Key Scaling Decision (M12)

Decision record for milestone **M12** of the _Platform Login and Credential
Sync_ initiative: do very large / high-churn shared collections justify
graduating the team-sharing layer from the M6 **Team-Key recipient-rewrapping**
model to an **MLS / TreeKEM** group-key scheme (RFC 9420, `openmls`)?

This is an evaluation milestone: the deliverable is a measurement plus a
documented decision. No `openmls` integration is shipped.

Related:

- Design: [Platform-Login-and-Credential-Sync.md](./Platform-Login-and-Credential-Sync.md)
  (§"Team Sharing Model", §"Versioning / epochs", §"True revocation").
- Implementation under measurement: `crates/ah-vault/src/team.rs` (M6).
- Benchmark + threshold constant: `crates/ah-vault/src/scaling.rs`.

## Background: the M6 model and its cost

A team owns a 256-bit **Team Key**. The Team Key is wrapped once _to each
member's X25519 public key_ (recipient/sealed-box wrapping). Each shared secret
is sealed under a fresh per-secret DEK, and that DEK is wrapped **to the Team
Key**, so every current member can decrypt.

Membership churn costs:

- **Add member** — wrap the _current_ Team Key to the new member only. `O(1)`.
  No existing ciphertext or DEK wrapping is touched.
- **Remove member** — the hard case. The removed member may have cached
  ciphertext and their own key, so removal **rotates the Team Key** (fresh key,
  epoch `+1`) and re-wraps the _new_ Team Key to the **remaining members only**.
  Each affected shared secret's DEK is then rewrapped forward (old Team Key →
  new Team Key) **without decrypting the payload**.

So a single member removal performs:

```
team_key_rewraps = members_after            (one per remaining member)  -> O(members)
dek_rewraps      = affected_shared_secrets   (one per secret)            -> O(secrets)
total_wraps      = members_after + affected_shared_secrets
```

The `O(members)` Team-Key re-wrap term is the scaling concern this milestone
quantifies.

## Benchmark

`crates/ah-vault/src/scaling.rs` provides `measure_removal_rewrap(members,
secrets)`, which builds a _real_ team, seals real shared objects, removes one
member through the production M6 `TeamState::remove_member` path, and rewraps
every shared object's DEK via the production `SharedObject::rewrap_dek`. It
returns a `RewrapCost` of **measured wrap-operation counts** — not a formula
estimate.

The metric is a deterministic **operation count** (number of public-key/DEK
wraps performed), deliberately chosen over wall-clock timing so the result is
exact, reproducible across machines, and not flaky in CI.

The verification test `test_rewrap_cost_benchmark_threshold` sweeps team sizes
`N = 8, 64, 512` with a fixed 4 shared secrets and asserts the cost
relationship:

| Team size N | Team-Key re-wraps (`N-1`) | DEK re-wraps (secrets) | Total wraps |
| ----------- | ------------------------- | ---------------------- | ----------- |
| 8           | 7                         | 4                      | 11          |
| 64          | 63                        | 4                      | 67          |
| 512         | 511                       | 4                      | 515         |

Observations the test asserts:

- **Linear in team size.** The Team-Key re-wrap count is exactly `N - 1`. The
  first difference between consecutive sweep points equals the difference in
  team size (slope 1): each added member adds exactly one re-wrap, with no
  super-linear blow-up. This is the `O(n)` signature MLS's sub-linear rekey
  would improve on.
- **DEK re-wrap term is flat in team size.** It tracks the number of shared
  secrets (`O(secrets)`), independent of `N`. A team with many shared secrets
  pays this term on every removal regardless of group-key scheme — MLS does not
  help here, because the live secret must remain readable by current members.
- **Concrete bottleneck number.** A 512-member removal performs 511 Team-Key
  re-wraps. Each X25519 recipient wrap is on the order of tens of microseconds,
  so even 511 wraps is single-digit milliseconds of CPU — cheap in absolute
  terms. The cost becomes a _bottleneck_ only under **high churn at large
  size** (many removals per unit time across many large collections), not from
  size alone.

The graduation threshold is captured as the policy constant
`MLS_GRADUATION_THRESHOLD_MEMBERS = 256` (`scaling.rs`), the team size at or
above which an MLS migration becomes worth _considering_ for a high-churn
collection.

## Forward secrecy / PCS analysis

MLS/TreeKEM buys two things over recipient-rewrapping: **sub-linear rekey**
(a member change touches `O(log n)` tree nodes, not `O(n)` recipients) and
**forward secrecy (FS) + post-compromise security (PCS)** via a continuously
ratcheting key schedule.

For an **at-rest secret store**, FS is _counter-productive_:

- FS means a compromise of current key material does not expose _past_ messages,
  because old key schedules are deleted. That is exactly the wrong property for
  a credential vault, where the value being protected is a **long-lived secret
  that every current member must always be able to decrypt right now**. We
  deliberately re-wrap the _same live secret forward_ on every rotation
  (`SharedObject::rewrap_dek` rewraps the DEK and leaves the payload ciphertext
  byte-for-byte unchanged). There is no stream of ephemeral messages to forget.
- The expensive part of TreeKEM — ratcheting and discarding prior epochs' keys —
  therefore protects nothing we care about. We _want_ the current secret to stay
  decryptable; FS actively fights that.
- **True revocation** of a secret an ex-member already read is **not** a property
  any group-key scheme provides. Once a member has decrypted a credential, they
  know it. Revoking it requires rotating it **at the upstream provider** (design
  §"True revocation"); the vault flags this (`RemovalOutcome::requires_upstream_rotation`)
  and can drive it via refresh automation. MLS would not change this at all.

So the only genuine MLS win for our use case is the sub-linear _rekey cost_ on
membership change — and the benchmark shows that cost is small in absolute terms
until teams are both **very large and very high-churn**.

## The `openmls` option and trade-offs

`openmls` is a mature, audited Rust implementation of RFC 9420. Adopting it for
a shared collection would buy `O(log n)` rekey on membership change. Costs:

- **Significant new complexity and a new dependency surface**: group state
  (ratchet tree, key schedule, epoch secrets), a delivery-service / ordering
  model for handshake messages, credential validation, and a key-package
  distribution flow — all of which must be persisted, synced through the blind
  relay, and recovered alongside the existing UMK/device model.
- **Impedance mismatch with at-rest secrets**: MLS is designed for FS-bearing
  _messaging_. We would be using it for a property (cheap rekey) while
  deliberately defeating the property it is built around (FS), which is an
  awkward and error-prone fit.
- **Interaction with the authorized-refresher provenance model (M7)**: the
  member-side Ed25519 provenance gate, lazy/eager rewrap, and epoch tagging are
  all built around the Team-Key model; an MLS migration reworks that surface.
- **No help for the `O(secrets)` term or for true revocation**, which are the
  parts operators actually feel for collections with many secrets.

## DECISION

**Keep the M6 Team-Key recipient-rewrapping model for v1.** Do **not** integrate
`openmls` now.

Rationale:

- The measured cost is linear and small in absolute terms (a 512-member removal
  is ~511 wraps, single-digit milliseconds of CPU). Recipient-rewrapping's
  simplicity, its clean fit with the per-secret-DEK / epoch / provenance model,
  and its zero extra dependencies decisively win at the team sizes we expect.
- Forward secrecy — MLS's headline security property — is counter-productive for
  an at-rest secret store whose current members must always decrypt, so adopting
  MLS would add large complexity to gain a property we do not want and a rekey
  speedup we do not yet need.
- True revocation is an upstream-provider rotation regardless of scheme, so MLS
  does not improve the security outcome that matters most.

**Revisit only** for collections that are **both** at or above
`MLS_GRADUATION_THRESHOLD_MEMBERS` (256) members **and** experience sustained
high churn (frequent removals), where the cumulative `O(n)` rekey cost begins to
dominate. At that point, evaluate an `openmls`-backed group key _for that
collection specifically_, while retaining the upstream-rotation step for true
revocation. Until a real collection crosses that bar, this remains deferred.
