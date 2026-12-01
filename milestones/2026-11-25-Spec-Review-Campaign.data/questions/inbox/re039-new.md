# New questions (reconcile re039)

No entry in `questions/index.tsv` asks either of these decisions (checked by decision against every row that names Aztec, snapshots, the load balancer or backend transport).

## new:1 — What does an Aztec AVM `ChainSnapshot` carry? (codetracer-pm)

A `ChainSnapshot` is a replay log of sealed blocks, so transactions still queued, L1-to-L2 messages injected since the last block, and contracts added through `registerContract` are silently left out of an export. Should the ideal snapshot carry them, or should `spec/Planned-Features/Aztec-AVM-Runtime.md` §6.7/§8.2 state that they are excluded?

- Finding: d021 F21, cluster `cov-codetracer-specs-spec-planned-features-s1`, "PXE state and define what is intentionally excluded. Round-trip test every facade operation before and after restoration." Holds in part, clears the bar (medium). The carrier part was fixed by codetracer-pm `b29f434d`.
- Options: (a) the snapshot also carries the queued transactions, the unsealed L1-to-L2 messages and the facade-registered contracts, and the round-trip test covers each; (b) the spec states that a snapshot holds sealed blocks and funding only and lists the exclusions.
- Report (`reports/d021/report.md`, Proposed amendments): "**F21 remainder**: say whether a snapshot carries queued transactions, L1-to-L2 messages injected since the last block, and contracts added by `registerContract`. Today it carries none of them, and no text says so."
- Ledger (`reports/d021/ledger-waiting.json`): "whether the ideal snapshot carries them is undecided".

## new:2 — How do load-balanced Agent Harbor replicas reach backends on other hosts? (agent-harbor)

The standalone `services.agent-harbor.load-balancer` module accepts any backend address and proxies over plain, unauthenticated HTTP, and the M10 gate passed "Backend connections use private network" on examples only; the fleet-hub path is safe because it asserts a loopback backend. Should the standalone module refuse a non-loopback backend without authenticated TLS, or is a multi-host backend design (as Durable-Execution-State-and-HA's replicas need) to be specified first?

- Finding: d023 F21, cluster `cov-agent-harbor-docs-s1`, "Private backend transport is assumed, not established." Holds in part, clears the bar (medium).
- Options: (a) a NixOS assertion refusing a non-loopback backend unless authenticated backend TLS is configured, with the rule in the `backends` description; (b) specify a multi-host backend transport (authenticated TLS or a private network) in the owning spec first, then enforce it; (c) restrict the standalone module to loopback backends.
- Report (`reports/d023/report.md`, Proposed amendments): "**F21 (amendment; I am not confident of the multi-host design):** The standalone `services.agent-harbor.load-balancer` should refuse, by a NixOS assertion, a non-loopback backend unless that backend has authenticated TLS configured. … The open design question is how replicas behind a load balancer (Durable-Execution-State-and-HA) reach their backends."
- Ledger (`reports/d023/ledger-waiting.json`): "waits_on": "A design for multi-host backends (none is specified; specs/Durable-Execution-State-and-HA.md describes replicas behind a load balancer)."
