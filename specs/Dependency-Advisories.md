# Dependency Advisories

How the workspace's Rust dependency graph is checked against the RustSec
advisory database, and how an advisory may be accepted. The configuration is
`deny.toml` at the repository root; `just check-cargo-deny` runs the check.

## Authoritative Requirements

IDs in this document use the namespace `DAD` (Dependency ADvisories).

### DAD-AREQ1: A new advisory fails the check

> **Status:** Proposed 2026-12-22, pending approval.

`just check-cargo-deny` runs `cargo deny --all-features check advisories bans`
over the workspace, against the pinned advisory database (DAD-AREQ6). An
advisory that affects a crate in the graph and is not
listed in `[advisories] ignore` of `deny.toml` fails it.
Unmaintained and unsound crates count wherever they are in the graph, not only
as direct dependencies. The config check fixes every other setting of
`deny.toml` and refuses a new one, which could narrow the graph or the
advisories.

The workspace is this repository's own. The `platform` submodule is a separate
Cargo workspace with its own lock file, which this check does not read: it
sees the `platform` crates this workspace depends on, at the versions of this
workspace's lock file, and no others.

cargo-deny compares advisories with crates from crates.io only. A crate that
`Cargo.lock` takes from a git repository, such as a patched fork, is not
checked, whatever its version; who moves such a pin checks its advisories.

### DAD-AREQ2: Every accepted advisory has a reason of its own and a date

> **Status:** Proposed 2026-12-22, pending approval.

Each entry of `[advisories] ignore` is a table naming the advisory `id` and a
`reason` that ends with `review by YYYY-MM-DD`. No two entries share a reason,
except the baseline's (DAD-AREQ3); reasons that differ only in their date
count as shared. A review-by date is at most 366 days ahead. An advisory that is accepted because the
affected code is not reached states, in its reason, the uses that make it so.
The RSA advisory `RUSTSEC-2023-0071` is accepted while production code uses an
RSA private key of that crate only for blinded signatures; it is revisited when
`rsa` 0.10 ships a fix.

### DAD-AREQ3: The baseline only shrinks

> **Status:** Proposed 2026-12-22, pending approval.

The advisories present when the check was introduced are the baseline: their
entries carry the reason
`pre-existing, triage tracked privately; review by 2027-02-15`, and the set of
their ids is frozen in `scripts/check_cargo_deny_config.py`. The entries with
that reason and the frozen set must be the same, so an entry that leaves the
baseline leaves both and cannot return without a change to the set. An entry leaves the
baseline when its advisory is resolved, or when it is renewed with a reason of
its own (DAD-AREQ2); a renewed reason does not reuse the baseline wording.

### DAD-AREQ4: Review-by dates are enforced

> **Status:** Proposed 2026-12-22, pending approval.

The day after an entry's review-by date, `just check-cargo-deny` fails and
names the entry, until it is renewed with a fresh reason or removed. From 30
days before that date it passes with a warning that gives the days left and
the entries that expire.

### DAD-AREQ5: Where the checks run, and that none touches the network

> **Status:** Proposed 2026-12-22, pending approval.

- **Pre-commit**, on a change to `deny.toml`, to the config check or to the
  scripts below: the config check (DAD-AREQ2, DAD-AREQ3, and that `deny.toml`
  leaves nothing out) and the tests, in well under a second. No
  date, review-by or snapshot age, ever blocks a commit.
- **Promotion of `agents` to `dev`**: `just check-cargo-deny`, all of the
  above with the review-by dates (DAD-AREQ4), the snapshot's age (DAD-AREQ6)
  and cargo-deny.

No step touches the network: no pre-push hook runs cargo-deny (the gates on
`agents` stay light, AGG-AREQ1 in
[Agents-Branch-Gates.md](Agents-Branch-Gates.md)), and the promotion's check
reads the advisory database from the Nix store and the dependency graph from
`Cargo.lock`, unchanged (`--locked`), so it runs where the gate declares no
network and gives the same result for the same commit and date. The crates'
sources and the `platform` submodule must be on the host already;
`cargo fetch --locked` gets the crates.

### DAD-AREQ6: The advisory database is a pinned snapshot

> **Status:** Proposed 2026-12-22, pending approval.

- The RustSec advisory database is the flake input `rustsec-advisory-db`
  (`flake = false`), pinned at a full commit sha in `flake.nix` and locked in
  `flake.lock`. `nix/rustsec-advisory-db.nix` builds it into the layout
  cargo-deny opens, a git repository whose commit carries the snapshot's
  date; the dev shell names it (`AH_RUSTSEC_ADVISORY_DB`) with its commit and
  date.
- `scripts/check-cargo-deny.sh` points `deny.toml`'s `db-path`
  (`$AH_CARGO_DENY_DB_PATH`) at a scratch directory linking that snapshot,
  runs `cargo deny check --disable-fetch` with `CARGO_NET_OFFLINE=true`, and
  logs the snapshot's commit and date.
- The dev shell's snapshot must be the one `flake.lock` pins: in a shell opened
  before a bump the check fails and asks for a reload.
- A snapshot older than 14 days gives a warning; older than 45 days, the
  check fails.
- A bump moves only this input, in a commit of its own whose message gives
  the database's commit sha and date and nothing else:
  `just bump-advisory-db [sha]` makes the change and prints the message. An
  advisory the new snapshot adds fails the check until it is resolved or
  accepted with a reason of its own (DAD-AREQ2); every bump thus shows the
  advisory set that changed with it. The bump is made weekly, or on demand.

## Verification

`scripts/test_check_cargo_deny_config.py` holds the repository's `deny.toml` to
the rules without a date, so renewing, accepting or removing an entry needs no
change to the tests. On small configurations with an injected date it shows
that the promotion check passes quietly well before a review-by date, warns
from 30 days before it and fails after it, while the pre-commit check passes on
any date; that a snapshot passes at 14 days old, warns from 15 and fails from
46, and fails when it is not the locked one; and that each rule fails on a
configuration that breaks it. `scripts/test_bump_advisory_db.py` runs
the bump with stand-ins for `git` and `nix`: only the input's pin moves, only
that input is updated, a failed update puts the old pin back, and a malformed
sha or a flake without exactly one pin is refused.
