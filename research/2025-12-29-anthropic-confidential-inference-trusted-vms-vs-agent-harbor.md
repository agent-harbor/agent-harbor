# Anthropic: “Confidential Inference via Trusted Virtual Machines” — Implications for Agent Harbor

Sources:

- Post: <https://www.anthropic.com/research/confidential-inference-trusted-vms> (Jun 18, 2025)
- Report PDF: <https://assets.anthropic.com/m/c52125297b85a42/original/Confidential_Inference_Paper.pdf>

This note summarizes Anthropic’s “Confidential Inference” design sketch (post + report), then maps it to Agent Harbor’s product direction (secure long-running agents, sandboxing, time-travel, and enterprise trust boundaries).

## What the post says (post-first)

### Confidential Inference: keep data encrypted except at the moment of compute

The motivating idea is straightforward:

- Sensitive data should remain encrypted everywhere **except** where it must be processed.
- Even at the point of processing, only a **highly constrained, verifiable** component should ever see cleartext.

Anthropic frames two reasons to invest here:

- **Model weight security** (protect frontier model weights against increasingly capable attackers).
- **User security** (protect sensitive prompts/outputs and prove privacy properties).

### The “trusted loader” (small TCB) + “untrusted rest” architecture

For user data, Anthropic points out that the cleartext necessarily appears in two places:

- the **API server** (prompt handling + tokenization + request logic),
- the **inference server** (running the model on accelerators).

The post focuses on the inference server: because confidential compute support on accelerators is uneven, they explore a split design:

- A small, **trusted “model loader and invoker”** (the only place that can decrypt).
- Everything else remains **untrusted** and can change frequently without compromising confidentiality.

The loader’s job is intentionally narrow:

- accept encrypted data, decrypt, send to accelerator,
- invoke accelerator calls, return results **re-encrypted** to the caller.

They describe exposing the trusted loader to the rest of the inference system as a “virtual accelerator” that only accepts programs signed by a secure CI system (and reviewed by multiple engineers).

### “Trusted environment” requirements: memory encryption + no debugging + attestation → key release

The post lists a minimum set of trusted environment features:

1. **Encrypted memory isolation** (hardware-enforced).
2. **Disabled debugging features**.
3. **Cryptographic attestation** that the expected code/config is running.

Operationally, the trust chain is anchored in a TPM-style measured boot:

- Boot measurements produce a hash representing the final system state.
- A key server validates this attestation and only releases decryption keys to a workload that proves it’s running the expected image/config.

Important limitation called out explicitly:

- The “share encrypted host memory with the accelerator” story is _not_ fully established yet in general, so they still rely on cloud provider controls at the physical/hypervisor layer for now.

### Future “frontier model” safeguards at the loader boundary

They mention possible additional controls if the risk profile worsens (capability increases):

- egress bandwidth limitations for servers holding cleartext weights,
- requiring a safety-classifier signature to run inference.

## What the report adds (deeper technical/security detail)

### Parties and threat model: “assume the attacker controls everything outside the TEE”

The report describes a multi-party context:

- **Model owner** (wants weights confidential),
- **Data owner / end user** (wants prompts/outputs confidential),
- **Service provider** (operates the hardware / cloud environment).

The baseline confidential computing threat model assumes threat actors can control:

- machines/VMs outside the enclave (including “out-of-enclave programs”),
- the network and storage backing the service (including encrypted weight buckets),
- and, in multi-party settings, that each party does not inherently trust the others.

The “goal” is that reading secrets inside the TEE becomes uneconomical or logically infeasible during execution.

### Design principle: enclave images aren’t secret; secrets arrive only after attestation

A common confidential computing pattern is emphasized:

- the enclave image itself should not embed secrets,
- secrets (weights keys, data keys) should be released only after a valid attestation,
- the enclave should expose a **minimal interface** to reduce exfil paths.

### Enclave build and binary assurance: reproducibility, audits, and supply chain risks

The report goes deeper on a practical problem: even if everyone audits source code, how do you know the running binary matches?

It outlines “binary assurance” approaches:

1. **Fully reproducible builds** (other parties can rebuild and compare).
2. **Binary analysis** (e.g., diffing/disassembling binaries against expected behavior).
3. **Third-party / open-source enclave owner** publishes a pre-assured binary (with verifiable assurances).

It also highlights:

- The enclave build environment is an unusually high-value supply-chain target (it produces the thing that will later decrypt secrets).
- Third-party content in enclave images (base images, interpreters, big libraries) increases attack surface; it recommends minimizing dependencies (e.g., “FROM scratch” style base images).
- Tooling downloads and build pipeline hygiene matter; the report cites historical examples of insecure build tool distribution (e.g., downloading build utilities over plain HTTP).

### Threats and risks: systemic vs introduced

The report separates:

- **Systemic risks** (inherent to confidential computing components you rely on), and
- **Introduced risks** (mistakes in your implementation/configuration).

#### Systemic risks (examples)

- Hardware isolation flaws (including CPU cache / side-channel attacks, physical attacks like cold boot).
- Kernel driver / enclave plumbing flaws (e.g., enclave attestation driver bugs).
- Hypervisor escapes or attestation signature forgery.
- Accelerator confidential compute flaws (debug features, side channels, “side-loaded” programs that can access confidential memory).
- Vendor supply-chain compromise (malicious functionality planted upstream).
- Cryptographic risks (algorithm breaks, implementation misuse, quantum-era concerns).
- **Attestation PKI compromise** (e.g., a signing key stolen or broken), enabling forged attestations.

#### Introduced risks (examples)

Insecure enclave handling:

- failing to verify the enclave at load time (“authenticated launch”),
- allowing the enclave to run in **debug mode**,
- enclave parsing bugs → arbitrary code execution inside the enclave or memory exfiltration,
- unnecessary open ports/dependencies expanding attack surface,
- traffic interception/manipulation (MITM) if DNS/TLS is mishandled (or cert validation is wrong).

Overly permissive policies and misconfiguration:

- overly permissive enclave egress policies (e.g., allowlists not kept up-to-date),
- failing to enable accelerator protection features (memory isolation, debug disablement, binding access to expected CPU, etc.),
- KMS policy mistakes allowing decrypt requests from outside the enclave,
- overly permissive “who can edit the KMS policy” access controls.

Lifecycle pitfalls:

- failure to revoke KMS access when decommissioning enclaves, especially after security flaws, enabling “Bring Your Own Vulnerable Enclave” patterns.

Long-term confidentiality risks:

- theft of encrypted weights still matters (“harvest now, decrypt later”).
- insufficient key rotation and excessive key reuse (weights are huge; volume makes misuse easier).

## Mapping to Agent Harbor

### What maps strongly

**1) “Small trusted core + untrusted rest” is directly applicable to agent harness design.**  
Anthropic’s trusted-loader idea is the same structural move Agent Harbor already makes:

- Keep the trusted computing base (TCB) small, stable, and auditable.
- Treat the rest of the system as untrusted (agent process, tool calls, repo code, external dependencies).

For Agent Harbor, this suggests doubling down on “minimal supervisor” architecture:

- make the harness the only component permitted to access sensitive material (tokens, decrypted workspace keys),
- isolate the agent runtime as a worker that _requests_ actions from the harness (similar to “untrusted inference server” requesting from the loader).

**2) Attestation-gated key release is an enterprise-grade primitive for “remote workspaces”.**  
If AH runs customer repos on AH-managed compute, confidential computing could enable:

- customer-managed (or jointly managed) key servers/KMS,
- repo/workspace decryption keys released only to **attested** AH runners that prove they’re running the expected harness build/config.

This is especially relevant for customers who want “agents on our codebase” without trusting the entire cloud control plane.

**3) Supply chain + reproducible builds show up as product trust requirements, not just engineering hygiene.**  
The report’s emphasis on reproducible builds and binary assurance has a clean AH analogue:

- signed, reproducible builds of the runner/harness components,
- strong dependency minimization for “trusted” components,
- and explicit “who can ship code into the TCB” controls.

### What does _not_ map (or maps weakly)

- **Model weight security** is not a primary AH concern unless AH begins hosting proprietary weights. AH mostly consumes model APIs; weight confidentiality is a vendor-side property.
- TEEs do **not** solve “the agent sees a secret and leaks it” if the workload itself is malicious or prompt-injected. TEEs protect against infra operators/attackers, not against the code you choose to run inside the TEE.

### Product implications (where this points AH)

- A “Confidential Task Mode” for enterprise:
  - encrypted workspace at rest,
  - per-run ephemeral keys,
  - key release gated by runner attestation,
  - encrypted time-travel snapshots + logs with customer-controlled access.
- Stronger **egress shaping** for long YOLO runs handling sensitive repos:
  - explicit outbound allowlists,
  - bandwidth caps,
  - structured outputs that minimize “raw secret” leakage in logs/artifacts.
- “Build assurance” as a first-class deliverable:
  - reproducible runner builds (or verifiable build provenance),
  - signed binaries/images and measurable boot policies.

## Competitive read

- Not a direct competitor; this is “model-provider infrastructure security” research.
- Classification: `infrastructure-layer` (confidential computing / attestation / key management) that can become a differentiator for agent platforms selling into security-sensitive enterprises.

## Actionable takeaways for Agent Harbor

- Treat “attested runner + key release” as a roadmap wedge for enterprise trust (customer-managed key server options).
- Keep the harness TCB intentionally small and make that a visible product claim (auditable/signed/minimal).
- If/when building “confidential mode”, plan for the hard parts the report highlights: build pipeline integrity, KMS policy lifecycle, and egress minimization—not just “run in a TEE”.
