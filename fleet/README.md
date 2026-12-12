# Fleet halves: patches the cloud sessions left to the fleet

This directory holds the parts of two security fixes that the cloud sessions
which wrote them could not land themselves, as patches for the fleet to
apply, build and test:

- `ah-cli-private-allowlist.patch`: SEC-464's interim private-destination
  allowlist in `ah`. That session was not allowed to build `ah-cli`,
  `ah-rest-server` or `ah-server`.
- `ah-sandbox-brokered-row.patch`: an `ah-sandbox` test that SEC-473 turns
  red on hosts with slirp4netns. That session's scope was `sandbox-core`
  alone.

Delete each patch in the commit that applies it, and `fleet/` with the last.

## SEC-464: the agent's LLM endpoint as a private destination

The interim allowlist itself is pending the owner's ruling (operator item
173).

### What it does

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

The same destinations are the filtering resolver's only exceptions to its
DNS-rebinding defence (SEC-473): an allowed name that resolves to a private
address (`gpu-box.lan`, a corporate proxy, a Tailscale name) resolves in the
sandbox only when a private destination names it or its address.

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

### Base

The patch was generated with `git diff` against this branch's tree at
`153cd43632` (which has `agents` `ff26680e87` merged). At that tree
`git apply --check fleet/ah-cli-private-allowlist.patch` passes.

The patch has been formatted with `rustfmt` (`style_edition = "2024"`). It has
**never been compiled.**

### How to land it

1. `git apply fleet/ah-cli-private-allowlist.patch`
2. Run, in the dev shell:
   - `just test-rust-package-focused ah-cli llm_private_destinations_admit_the_llm_endpoint_at_its_port`
   - `just test-rust-package-focused ah-cli host_loopback_ports_are_only_the_llm_endpoints_own`
   - the `ah-cli` tests that launch Linux sandboxes with an LLM endpoint
     (`just test-rust-package ah-cli`)
   - `just lint-rust`
3. Delete the patch in the same commit, and update the sentence of
   `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7 ("Private destinations")
   that names this patch as not yet built.

### Gates the fleet must also run

These are left open by the reviews of this branch.

- **Tests in other crates whose sandboxes reach host or LAN addresses.** The
  broker now refuses those destinations unless they are admitted. Candidates
  are in `ah-cli`, `ah-sandbox` and `ah-delegated-agent-session`.
- **Not covered by this patch:**
  - `connector_call.rs`'s sandbox (it names host loopback ports only);
  - capture-route upstreams on the LAN.

  These reach a private destination only through the user's file until the
  owner rules.

## SEC-473: the `ah-sandbox` brokered row names its target

### Why the row turns red

`network_brokered_row` (`crates/ah-sandbox/tests/spec_admission_linux.rs`)
checks that a name the egress broker grants at run time becomes reachable. It
answers `granted.test` from a hermetic DNS stub with a listener on one of this
host's own addresses. Two checks now refuse that address:

- slirp4netns's host-reach broker refuses the host's addresses (SEC-464);
- the filtering resolver refuses an internal answer for an allowed name
  (SEC-473).

A grant opens a name, never the host's network, so after the grant the row's
fetch still fails, on every host with slirp4netns.

### What the patch does

- `Launch` gets a `private_destinations` field, which `run_confined` passes
  to `Sandbox::with_private_destinations`.
- The brokered row names its listener as
  `PrivateDestination::Service(ip:port)`, the private destination a launcher
  would name. That one entry opens the listener's port to the host-reach
  broker and makes its address an exception for the resolver.
- The row's denials are unchanged: a private destination installs no egress
  allowlist, so the direct fetch by address and the fetch before the grant
  are still refused.

### Base

The patch was generated with `git diff` against this branch's tree, where
the test file is the one `agents` `ff26680e87` holds. It has been formatted
with `rustfmt`, and `cargo check -p ah-sandbox --tests` passes with it
applied. It has **not been run**: the session's container has no
slirp4netns.

### How to land it

The patch lands together with the branch that carries it, which also
carries SEC-464: that alone already turns the row red.

1. `git apply fleet/ah-sandbox-brokered-row.patch`
2. On a host with slirp4netns, run, in the dev shell:
   `just test-rust-package ah-sandbox e2e_linux_local_spec_fields_enforced_inside_sandbox`
3. Delete the patch in the same commit.
