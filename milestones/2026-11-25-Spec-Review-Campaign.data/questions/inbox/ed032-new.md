# Q-503 follow-up questions (confirm-ed032 fork)

## N-503a. Secrets on argv (`@FILE:`) under the trust-profile rule

Q-503 lists "secrets delivered other than through argv" (r4rbx F7, record `issues/2026-11-12-file-puts-secrets-into-the-command-line-of-elevated-processes.md`), but the exposure there is to _other_ local users (`/proc/<pid>/cmdline` is world-readable on Linux without `hidepid`), which the rule's premise ("the owner writes all software that runs as the owner's user") does not cover. Does the rule still apply (accept argv in `trusted`), or is argv delivery of secrets fixed in every profile?

- **A. Fix everywhere (record option 1):** forbid secrets on argv corpus-wide; typed delivery (env-from-file, stdin, fd); migrate the runner profile to `ACTIONS_RUNNER_INPUT_TOKEN`. Matches every precedent in the corpus (GARM, runner enrolment, Terraform-Provider-Host §3.2).
- **B. Env-from-file now, `@FILE:` for non-secrets (option 2).**
- **C. Apply Q-503 literally:** `trusted` keeps `@FILE:` for secrets with the bound written down; `hardened` retires it (M8). Departs from the corpus precedent.

Evidence: the record § "Needs owner decision"; `Windows-System-Resources.md` §"@FILE:<path> argv substitution"; `Terraform-Provider-Host.md` §3.2 "Credentials never in argv or env". The broker-reads-any-path half was applied under Q-503 (M8 H2).

## N-503b. Attestation provisioning: broker signature vs authenticated HPKE (rb-b8 F0)

Q-503 lists "broker signatures vs authenticated HPKE (rb-b8 F0)", record `issues/2026-11-29-the-attestation-agent-installs-any-secret-encrypted-to-its-public-ephemeral-key-so-a-relay-can-substitute-one.md`. The adversary there is a network relay, not code running as the owner, and `ReproOS-Remote-Attestation.md` §8 states the goal "with no human, operator, or intermediary able to intercept it" for every profile, so accepting the relay in `trusted` would contradict a committed spec. Which control closes it, in every profile?

- **A. Broker signature** over the session binding, destination name, ciphertext digest and deployment identity, under a trust anchor in the measured configuration (new tag `reproos.provisioned-secret.v2`).
- **B. Authenticated HPKE (`auth`/`auth_psk`)** with the sender key pinned in the measured configuration.
- **C. Apply Q-503 literally:** accept in `trusted`, close in `hardened` (M8). Requires amending §8's stated goal.

Evidence: the record § "Expected"; `ReproOS-Remote-Attestation.md` §8, §8.1, §11 (MITM row).
