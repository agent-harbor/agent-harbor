<!-- cspell:ignore ROSPC newspec -->

Priority: high (new specification)

# newspec-9. Does a public personal-cloud site get a Metacraft-provided domain name?

**Question.** When a user makes a personal-cloud service public (ROSPC-AREQ3), may it use a
Metacraft-provided subdomain, or only a domain the user owns?

**Blocks.** reprobuild-pm `spec/ReproOS-Personal-Cloud.md` § "Public exposure grant" → "Domain
names"; whether Metacraft operates a DNS record service (plan milestone for public exposure).

**Options.**

1. **Yes, under a dedicated domain on the Public Suffix List** (so sites cannot share cookies and
   abuse does not touch `metacraft-labs.com`). Consequence: Metacraft controls those names and
   could redirect visitors; Certificate Transparency monitoring on the instance detects it but
   cannot prevent it.
2. **The user's own domain only.** Consequence: Metacraft stays out of the name; the user needs a
   registrar step.
3. **Both, the user's own domain preferred in the UI (recommended).**

**Drafted wording (option 3):** "A public service uses a domain the user owns or, if the user
prefers, a name under Metacraft's dedicated personal-site domain; beside the latter the UI states
that Metacraft controls the name, though not the site."
