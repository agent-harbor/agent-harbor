<!-- cspell:ignore ROSPC newspec -->

Priority: high (new specification)

# newspec-4. Who holds the cloud account behind a user's personal ReproOS server?

**Question.** Personal cloud servers (ROSPC-AREQ2/5) run on someone's cloud account. Metacraft-
operated hosting on confidential-VM-capable providers billed through the subscription, the
user's own provider account, or both?

**Blocks.** reprobuild-pm `spec/ReproOS-Personal-Cloud.md` § "Hosting model" and § "Abuse
handling without content access"; `milestones/ReproOS-Personal-Cloud.milestones.org` (the
provisioner milestone and the abuse-review gate).

**Options.**

1. **Metacraft-operated, CVM providers only.** The full "not accessible to our team" claim holds
   (confidential VM, attestation checked by the user's device, no operator access path,
   third-party hardware only). Metacraft pays the provider and is the hosting party for abuse
   reports and legal requests on public sites; the offer is limited to providers and regions
   with confidential VMs.
2. **The user's own provider account.** Metacraft holds no provider credential and has no hosting
   role; the user pays the provider; on a provider without confidential VMs the provider, not
   Metacraft, is in the trust base and the UI says so.
3. **Both, through one provisioning interface (recommended),** with option 1 the default and
   offered only on the CVM tier.

**Drafted wording (option 3):** "Both hosting models exist behind one infra resource. Metacraft-
hosted instances run only on confidential VMs of third-party providers and are the default; a
user may instead provision into their own provider account."
