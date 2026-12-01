<!-- cspell:ignore ROSMCAT newspec sideloaded -->

Priority: high (new specification)

# newspec-3. Whose Apple signing identity signs the modified apps put on a user's iPhone?

**Question.** The user-defined app store installs user-built or modified apps on the user's own
iPhone through Developer Mode, which needs an Apple signing identity. Is it the user's own Apple
identity, a Metacraft-operated developer account, or a Metacraft EU alternative marketplace?

**Blocks.** reprobuild-pm `spec/ReproOS-Mobile-Device-Management.md` § "Stock iOS" → "Signing
identity" (and § "Security" → "Signing keys"); `milestones/ReproOS-Mobile-Catalog.milestones.org`
(the iOS milestones' external prerequisite). Serves ROSMCAT-AREQ4.

**Options.**

1. **The user's own identity (recommended).** A free personal team (7-day profiles, at most 3
   sideloaded apps per device, many entitlements unavailable, no official automation API: the
   desktop would reimplement Xcode's account sign-in) or the user's own paid membership (1-year
   profiles, App Store Connect API automation, most entitlements). Credentials stay on the
   user's desktop. The paid membership is presented as the reliable path, the free team as
   best effort with weekly refreshes.
2. **A Metacraft-operated developer account signing for users.** Apple's terms tie registered
   devices to the account holder; the 100-device limit is per account; Metacraft becomes
   answerable to Apple for every app. Not scalable and contractually exposed.
3. **A Metacraft EU alternative marketplace.** EU only, under Apple's notarization review and
   business terms; a public store, not a personal one.

**Drafted wording (option 1),** replacing the decision block: "Apps on a user's iPhone are
signed with the user's own Apple identity, held on the controller. A paid developer membership
is the supported path; a free personal team works with weekly refreshes and the limits in the
table."
