<!-- cspell:ignore Fairphone Graphene ROSMOB newspec relock relockable relocking -->

Priority: high (new specification)

# newspec-2. Which Android base does the ReproOS phone build from?

**Question.** The mobile edition is Android-based (ROSMOB-AREQ1). Does ReproOS build plain AOSP
itself, derive from GrapheneOS, or derive from LineageOS? The choice fixes the device list, the
security posture and the maintenance load.

**Blocks.** reprobuild-pm `spec/ReproOS-Mobile.md` § "Platform" → "The Android base" and
"Supported devices"; `milestones/ReproOS-Mobile.milestones.org` ROSMOB-M0 (review) and ROSMOB-M1
(its external prerequisite).

**Options.**

1. **Plain AOSP built by ReproOS.** Maximum independence. Google publishes AOSP in periodic drops
   and no longer maintains Pixel device trees there, so device support and security-patch
   integration become a large continuous load, and all hardening is ours to build.
2. **Derive from GrapheneOS (recommended)** for supported Pixels, rebuilt reproducibly with
   ReproOS's own keys and changes. Hardening, verified-boot relocking and key-attestation practice
   already exist; a sandboxed Google Play layer is available. Pixel-only; a derivative must
   respect GrapheneOS's naming and key policies, and its terms for derivatives must be confirmed
   with that project. The build stays able to take a plain-AOSP port later for relockable
   non-Pixel devices (for example Fairphone).
3. **Derive from LineageOS.** Hundreds of devices, but most cannot relock with a custom key,
   security posture varies by device, vendor patches often lag.

Licensing is permissive in all three; vendor firmware is a pinned binary input in all three.

**Drafted wording (option 2),** replacing the decision block: "The platform is built from a
GrapheneOS-derived tree for supported Pixel devices, reproducibly and with ReproOS's own keys.
Other relockable devices are added as plain-AOSP device ports."
