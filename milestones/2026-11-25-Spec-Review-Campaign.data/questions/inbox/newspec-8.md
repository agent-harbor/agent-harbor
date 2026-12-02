<!-- cspell:ignore ROSMCAT newspec -->

Priority: high (new specification)

# newspec-8. May the user-defined app store patch and re-sign a proprietary APK for the user's own phone?

**Question.** On a stock Android phone the only way to modify a closed-source app is to patch its
bytecode or resources and re-sign it. Is that allowed for the user's own devices?

**Blocks.** reprobuild-pm `spec/ReproOS-Mobile-Catalog.md` § "Modified apps" (bridge path on
`androidStock`) and its decision block; the agent's refusal rules there. Serves ROSMCAT-AREQ4.

**Options.**

1. **Never.** Stock phones receive only apps built from source and unmodified APKs. Consequence:
   most mainstream apps cannot be modified on stock phones; no licence exposure.
2. **Allowed for the user's own devices (recommended),** within the invariants: no licence or
   Play Integrity circumvention, no paid-feature unlocking (ROSMCAT-I2), and the patched binary
   never leaves the user's local store; only the patch may be shared (ROSMCAT-I3). Consequence:
   each app's licence terms are a per-app risk the user accepts; the agent refuses patches that
   fall under ROSMCAT-I2.
3. **Allowed, and patched binaries shareable as Remixes.** Consequence: redistributes third-party
   code; conflicts with ROSMCAT-I3.

**Drafted wording (option 2):** "On `androidStock` the bridge path is a patched and re-signed APK
for the user's own devices. The patch may be published; the patched binary never leaves the
user's store; the agent refuses a patch that ROSMCAT-I2 forbids."
