<!-- cspell:ignore decentralised newspec -->

Priority: high (new specification)

# newspec-1. Which of the six new ReproOS capabilities are v1, and which come later?

**Question.** ReproOS v1 is "desktop + workstation only" today. Where do the mobile edition, the
Android/iOS catalog with phone management, personal cloud services, hardened mode, pre-installed
Input Magic and decentralised groups sit on the roadmap?

**Blocks.** reprobuild-pm `Marketing/ReproOS-Product-Vision.md` § "Out of scope for v1" (its line
"Mobile / phone variant. v1 is desktop + workstation only." no longer holds as written);
`spec/Status-Taxonomy-And-Roadmap.md` § Roadmap and the platform matrix's ReproOS row; the
`:status:`/ordering of the new milestones files (`ReproOS-Mobile`, `ReproOS-Mobile-Catalog`,
`ReproOS-Personal-Cloud`, `ReproOS-Hardened-Mode`, `ReproOS-Input-Magic`, Roaming RR6). The
specs themselves are written not to depend on the answer.

**Options.**

1. **v1 stays desktop; everything new is planned now and lands after v1 (recommended), in
   this order:** (a) Input Magic pre-installed with what its own first layers deliver on Linux,
   since it is small and the desktop is v1's product; (b) the Android catalog on desktop plus
   managing existing Android phones from the desktop; (c) hardened mode (heavy: a second
   isolation architecture, offered by the installer only once it passes its adversarial audit);
   (d) personal cloud (needs the confidential-VM cloud images, roaming and the VPN first;
   services private to the VPN ship before public ones, which wait for a legal review of abuse
   handling);
   (e) the native Android-based ReproOS phone and its shell experiments; (f) iOS device
   management; (g) decentralised groups once metacraft-pm chooses the technology. Consequence:
   v1's credibility boundary is unchanged; marketing may describe these only as roadmap.
2. **Pull phone management into v1** (Android and iOS stock devices managed from the desktop,
   user-defined store), native phone later. Consequence: v1 takes on the iOS signing and
   stock-Android management risk and the catalog adapters for both stores.
3. **Pull hardened mode into v1** as an installer choice. Consequence: the installer gains a
   second system architecture before v1; the v1 date moves by that work.
4. **Something else** (state per capability).

**Drafted wording for option 1**, replacing the vision's mobile bullet:

> - The Android-based ReproOS phone ([ReproOS-Mobile.md](../spec/ReproOS-Mobile.md)) and
>   managing existing Android and iOS phones from the desktop
>   ([ReproOS-Mobile-Catalog.md](../spec/ReproOS-Mobile-Catalog.md)). v1 is desktop +
>   workstation; the Android catalog and stock-Android management are the first mobile
>   step after it, the native phone follows, and iOS device management after that.
> - Hardened mode ([ReproOS-Hardened-Mode.md](../spec/ReproOS-Hardened-Mode.md)) and personal
>   cloud services ([ReproOS-Personal-Cloud.md](../spec/ReproOS-Personal-Cloud.md)) are
>   post-v1; the installer offers hardened mode only once it has passed its adversarial audit.
