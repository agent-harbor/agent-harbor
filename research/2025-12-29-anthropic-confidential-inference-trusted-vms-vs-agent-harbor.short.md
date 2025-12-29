# TL;DR — Anthropic “Confidential Inference via Trusted VMs” vs Agent Harbor

- Idea: keep prompts/weights encrypted everywhere except inside a tiny, verifiable **trusted loader** that decrypts → calls accelerator → re-encrypts.
- Mechanism: TPM/measured boot → **attestation** → key server releases decryption keys only to approved images/config (debug disabled, isolated memory).
- Report highlights hard parts: reproducible/signed builds, supply-chain risk, side-channels, hypervisor/driver bugs, PKI/KMS misconfiguration, MITM, “debug-mode” pitfalls, and lifecycle revocation mistakes.
- AH mapping: same structural pattern (small TCB + untrusted rest) and a clear enterprise wedge: **attested runners + customer-managed key release** for encrypted workspaces/snapshots.
- Non-mapping: TEEs don’t stop an agent from leaking secrets it legitimately sees; AH still needs egress controls, logging discipline, and sandbox policy.
