# Self-hosting and verifying the Agent Harbor embed SDK

<!-- cspell:ignore IPNS ipns IPFS multibase multihash bafk bafkrei sha3841 -->

This is the operator-facing companion to TPWI M13. It is for the **site** that
embeds Agent Harbor, not for Agent Harbor operators.

## Why you might want to

From your perspective the embed SDK is **AH-authored code running with full
access to your page**. Agent Harbor's own security model says the SDK holds no
secrets, and that is true — but it does not answer your question, which is
whether a compromised or _targeted_ build could read your users' data.

`Third-Party-Web-Integration.md` makes the reduction of that trust to
**verification** a production contract rather than an optional mitigation. Three
things are on offer, and you can take all three:

1. **Subresource Integrity.** You pin an exact hash, so Agent Harbor's CDN
   cannot serve a _different_ SDK to your site specifically. You review a
   version and upgrade deliberately.
2. **Reproducible builds in a public transparency log.** Every release is
   measured into an append-only log, so a targeted build cannot be pushed to one
   site without being publicly visible. You — or any auditor — can rebuild the
   published source and check that the hash you pinned is the hash of code you
   read.
3. **Self-hosting.** You fetch the bundle once, verify it, and serve it from your
   own origin. This removes Agent Harbor's live delivery from the loop entirely.

## What a production registration requires

Client registration **refuses** a production client that does not pin an
immutable release. There is no flag to turn this off; a registration with no pin
at all is refused outright, and a pin that is not immutable is refused with the
specific defect.

The right-hand column names the refusal _as the platform spells it today_
(`third_party::registration::record::RegistrationRefusal` and
`third_party::sdk::release::SdkReleaseRefusal`). There is no client-facing
registration endpoint yet, so these are Rust variant names rather than wire
error codes — named so you can find the check rather than take this table's word
for it.

| Requirement                                 | Refusal if absent                  |
| ------------------------------------------- | ---------------------------------- |
| A pin at all, for a production client       | `SdkReleaseRequired`               |
| `https:`                                    | `NotHttps`                         |
| No `latest` in **any** path segment         | `MutableVersionTag`                |
| Content-addressed URL (AH-hosted pins only) | `UnpinnedUrl`                      |
| An `integrity` attribute                    | `MissingIntegrity`                 |
| The release's own published SRI             | `IntegrityIsNotTheReleases`        |
| A release this deployment has verified      | `UnknownRelease`                   |
| An immutable CID, never an IPNS name        | `Distribution(IpnsName)`           |
| Subresources matching the signed manifest   | `SubresourcesDisagreeWithManifest` |

`latest` is matched **case-insensitively and by containment**, in every segment:
`latest`, `LATEST`, `Latest`, `v-latest`, `latest-rc` and `3-latest` are all
refused, in a directory or in a filename. A hexadecimal content hash cannot
contain `l`, `s` or `t`, so this rule never rejects a legitimate hashed path.

## The generated integration snippet

This is the **default** the registration console emits: the versioned, SRI-pinned,
log-proof-carrying form, because the path of least resistance has to be the pinned
one.

```html
<!-- Agent Harbor embed SDK ah-embed@1.0.0
     artifact sha256: <64 hex>
     immutable CID:   bafkrei…
     transparency:    log=agent-harbor/sdk-releases/v1 tree_size=… leaf=…
     source commit:   <40 hex>
     Verify before deploying:
       curl -sL https://static.agent-harbor.com/sdk/ah-embed.<64 hex>.js | sha256sum
-->
<script
  src="https://static.agent-harbor.com/sdk/ah-embed.<64 hex>.js"
  integrity="sha384-…"
  crossorigin="anonymous"
></script>
```

`crossorigin="anonymous"` is not decorative: without it the browser will not
apply the `integrity` check to a cross-origin script at all.

## Verifying a release before you pin it

The signed release manifest carries
`{sdk_release_id, artifact_sha256, sri, cid, transparency_log_entry,
source_commit, build_derivation}`. Four checks, and **all four** matter:

1. **The measured artifact.** `sha256(bundle bytes)` equals `artifact_sha256`.
   This is the measurement; everything else refers to it.
2. **The SRI value.** `sha384(bundle bytes)`, base64 with padding, equals the
   `sri` member. It is a _different_ algorithm over the _same_ bytes, so it is an
   independent check rather than a restatement.
3. **The CID.** The content identifier is CIDv1, raw codec, sha2-256, multibase
   `b`. Its embedded multihash digest must equal `artifact_sha256`. A CID is a
   **distribution locator**, not the measurement — a syntactically valid CID
   pointing at other bytes is refused.
4. **Transparency-log inclusion.** The log entry commits to `artifact_sha256`,
   the CID, the source commit and the build derivation, and its inclusion proof
   verifies against the log's published root.

### Why never IPNS

An IPNS name resolves to whatever its publisher last signed. Pinning one would
put Agent Harbor's live delivery back in the loop through the back door — the
exact thing content addressing is for. IPNS locators are refused **by name**:
`/ipns/…`, `ipns://…`, a bare base36 `k…` libp2p-key, and the binary
`0x01 0x72` libp2p-key codec.

### Auditing the log over time

Inclusion says "this release is in the log **now**". Append-only-ness is what
says the log cannot be _edited_, and it is a separate check: record the log's
root when you pin a release, and later ask for a **consistency proof** between
that root and the current one. It exists if and only if the tree you recorded is
a prefix of the tree you are looking at, so a deleted or rewritten entry is
detectable even though the operator controls the log.

## Self-hosting, step by step

1. Fetch the bundle from the immutable URL or from IPFS by CID.
2. Verify all four properties above.
3. Commit the bytes to your own repository, or upload them to your own CDN.
4. Serve them from your origin, still with the `integrity` attribute — it is what
   pins the bytes once the URL is yours.
5. Register the pin with `hosting: self_hosted`.

For a self-hosted pin the URL's _shape_ is yours: Agent Harbor does not require a
content hash in it, because the `integrity` attribute is the thing that pins the
bytes. `latest` is still banned, because a mutable URL under an immutable cache
directive is a hazard on any origin.

`@agent-harbor/embed` exports the same checks so your own build can fail before a
deploy rather than after one:

```ts
import { checkIntegrityAttribute, checkPinnedSdkUrl } from '@agent-harbor/embed';

const defects = [...checkPinnedSdkUrl(url, 'self_hosted'), ...checkIntegrityAttribute(integrity)];
if (defects.length > 0) throw new Error(JSON.stringify(defects));
```

## The part SRI does not cover, and what to do about it

An `<iframe>` is **not** SRI-pinnable the way a `<script>` include is. In Mode B
the embed is a privileged broker over the tools you registered: it cannot read
your DOM, but it **can drive the tool channel you intentionally exposed**.

So the enforcement point is not iframe SRI — there is no such thing — it is your
own pinned SDK layer. `@agent-harbor/embed` ships it:

```ts
import { SiteEnforcementLayer, freezeToolManifest } from '@agent-harbor/embed';

const frozen = freezeToolManifest({
  rateLimitWindowMs: 60_000,
  tools: [
    {
      name: 'read_document',
      parameters: [{ name: 'id', type: 'string', required: true }],
      maxCallsPerWindow: 30,
    },
  ],
});
if (!frozen.ok) throw new Error(JSON.stringify(frozen.defects));

const enforcement = new SiteEnforcementLayer(frozen.frozen);
// Every call from the embed goes through this, and nothing else does.
const decision = enforcement.invoke(call);
```

It freezes the manifest (a deep-frozen **copy**, so mutating your own object
afterwards changes nothing it enforces), validates call schemas, rejects
unregistered tools, rate-limits per tool, logs **every** invocation — refused
ones included, because a log of successes cannot show an attack that was stopped
— and refuses any call that does not match the manifest hash it initialized
with.

It also bounds hostile arguments before it looks at them: an explicit,
**iterative** depth walk (so a deeply-nested payload is a refusal rather than a
stack overflow), a node-count bound, a string-length bound, a cycle check, and a
refusal of symbol-keyed members, which would otherwise be invisible to the schema
check while still reachable by a handler that reflected over the object.

## What you still trust Agent Harbor for

Stated plainly rather than papered over. Because Agent Harbor is your
authorization server and broker, you trust it to honour scopes, limits and
revocation — the normal relationship you have with any identity provider,
mitigated by audit logs and by the fact that the bring-your-own-subscription
credential never reaches Agent Harbor. For Mode B tool data transiting the relay
in memory, Agent Harbor is a **data processor**: the no-store profile and the
real-plane isolation gate reduce that exposure but do not cryptographically
eliminate it, because you cannot prove from outside that a server does not log.

What you do **not** have to trust is Agent Harbor's live-delivered client code.
That is what this document is about.
