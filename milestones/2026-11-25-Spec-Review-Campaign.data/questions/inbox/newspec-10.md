<!-- cspell:ignore ROSMOB newspec -->

Priority: high (new specification)

# newspec-10. What Google services does the ReproOS phone carry?

**Question.** Many Android apps expect Google Play services (push, Maps, licensing). Does the
ReproOS phone ship none, ship microG, or offer Google's own Play apps sandboxed as an opt-in?

**Blocks.** reprobuild-pm `spec/ReproOS-Mobile.md` § "Platform" → "Google services"; the app
compatibility corpus of ROSMOB-M1 in `milestones/ReproOS-Mobile.milestones.org`.

**Options.**

1. **None in the image, sandboxed Google Play as a per-profile opt-in (recommended).** Smallest
   default attack surface; a user who needs Play-dependent apps installs Google's Play apps as
   ordinary unprivileged apps in one Android user profile; nothing Google-made is redistributed.
2. **None at all.** Apps needing Firebase push, Maps or Play licensing degrade or fail.
3. **microG preinstalled.** Wider compatibility out of the box, but needs privileged signature
   spoofing in the platform, which weakens the security posture.

In every option, apps requiring Play Integrity strong integrity do not work.

**Drafted wording (option 1):** "The image carries no Google services. Sandboxed Google Play is a
catalog entry the user may install into one Android user profile, as unprivileged apps."
