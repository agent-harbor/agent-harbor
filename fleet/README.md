# Fleet half: SEC-464's interim private-destination allowlist in `ah`

This directory holds the one part of SEC-464's interim allowlist that the
session which wrote it could not build. It is a patch to `ah-cli`. The cloud
session was not allowed to build `ah-cli`, `ah-rest-server` or `ah-server`,
so the fleet builds and tests it.

The interim allowlist itself is pending the owner's ruling (operator item
173).

## What it does

**The problem.** slirp4netns's host-reach broker (`sandbox-core`,
`slirp4netns_host_reach`) refuses the host's LAN for every internet launch:
its on-link prefixes and the private ranges. That includes the agent's own
LLM endpoint when it sits there: a model server on the LAN, a VPN or
Tailscale address, or an intranet gateway.

**The crate side, on this branch.** `sandbox-core` admits:
- the destinations a launcher names with
  `Sandbox::with_private_destinations` (`sandbox_core::PrivateDestination`);
- the ones the user lists in `sandbox-private-destinations.toml` in their
  Agent Harbor configuration directory.

**This patch** makes `ah agent start` (`crates/ah-cli/src/agent/start.rs`,
the Linux sandbox arm) name the agent's own LLM endpoint there:
- `llm_private_destinations` returns:
  - the remote LLM proxy's `address:port` when the relay reaches it through
    the egress allowlist;
  - otherwise each endpoint `llm_endpoint_urls` names (an explicit
    `--llm-api`, the base-URL variables, or the agent's default provider),
    at its port, through `PrivateDestination::from_endpoint_url`.
- These endpoints admit nothing:
  - one on the host's loopback (the named host loopback ports open it);
  - a link-local or metadata address;
  - a URL that is not `http(s)`.
- The result goes to `Sandbox::with_private_destinations` beside
  `with_egress_allowlist_networks`.
- New test `llm_private_destinations_admit_the_llm_endpoint_at_its_port`
  in `start_tests.rs`.

## Base

The patch was generated with `git diff` against this branch's tree at
`153cd43632` (which has `agents` `ff26680e87` merged). At that tree
`git apply --check fleet/ah-cli-private-allowlist.patch` passes.

The patch has been formatted with `rustfmt` (`style_edition = "2024"`). It has
**never been compiled.**

## How to land it

1. `git apply fleet/ah-cli-private-allowlist.patch`
2. Run, in the dev shell:
   - `just test-rust-package-focused ah-cli llm_private_destinations_admit_the_llm_endpoint_at_its_port`
   - `just test-rust-package-focused ah-cli host_loopback_ports_are_only_the_llm_endpoints_own`
   - the `ah-cli` tests that launch Linux sandboxes with an LLM endpoint
     (`just test-rust-package ah-cli`)
   - `just lint-rust`
3. Delete `fleet/` in the same commit, and update the sentence of
   `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7 ("Private destinations")
   that names this patch as not yet built.

## Gates the fleet must also run

These are left open by the reviews of this branch.

- **Tests in other crates whose sandboxes reach host or LAN addresses.** The
  broker now refuses those destinations unless they are admitted. Candidates
  are in `ah-cli`, `ah-sandbox` and `ah-delegated-agent-session`.
- **Not covered by this patch:**
  - `connector_call.rs`'s sandbox (it names host loopback ports only);
  - capture-route upstreams on the LAN.

  These reach a private destination only through the user's file until the
  owner rules.
