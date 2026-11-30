# Third-Party Connector Registration

Agent Harbor's **Mode A** integration calls a connector endpoint that you host
and register. This page documents the registration rules you have to meet
_before_ you write the integration, rather than discovering them when a
registration is refused.

It covers two rules in full. The first — the host repertoire — is the only
registration rule that can require you to change infrastructure rather than
configuration. The second is the opposite shape: a rule that never refuses you,
and so is a rule you would otherwise only learn about from a support ticket.

## Connector hosts must be ASCII after IDNA mapping

<!-- cSpell:ignore ｅxample -- a DELIBERATE homograph: this document
     demonstrates the mapping, so the fullwidth character must render as itself.
     Scoped to this file so a stray fullwidth `e` elsewhere still fails. -->

**The rule:** a connector host must be pure ASCII after IDNA mapping.

A site whose backend lives at an internationalized hostname must give its
connector endpoint an ASCII name — either an ASCII hostname of its own, or the A-label of
the internationalized one if that A-label's _decoded_ form is also ASCII (it
normally is not, and then the A-label is refused too).

Concretely:

| Presented connector host                                  | Registrable                     |
| --------------------------------------------------------- | ------------------------------- |
| `connector.example.com`                                   | yes                             |
| `connector.xn--caf-dma.test` (the A-label of `café.test`) | **no**                          |
| `connector.café.test`                                     | **no**                          |
| `connector.ｅxample.com` (a fullwidth `e`)                | yes, as `connector.example.com` |

A refused host reports which code point it was refused for, and the refusal
message names this section.

### Why the restriction exists, and what it is not

It is **not** a shortfall in the IDNA implementation, and the fix is not "use a
full UTS-46 mapping". A connector endpoint is a machine-to-machine URL that a
third party registers once; it is never typed by a user and never displayed to
one. So an internationalized name buys nothing, while every accepted non-ASCII
code point is a surface on which a registered host can be made to _look_ like a
name Agent Harbor denies — a cloud-metadata address, a cluster-internal service,
a loopback alias.

The mapping Agent Harbor does apply exists to catch exactly that, in the
direction that is safe: the forms that are _confusable with ASCII_ — fullwidth
letters and digits, the three non-ASCII full stops, the ignorable soft hyphen
and byte-order mark — are mapped **into** their ASCII spelling, so a lookalike
of a denied name normalizes _into_ the denied name and is refused instead of
slipping past it. Any other non-ASCII code point, and any `xn--` label whose
decoded form still contains non-ASCII after mapping, is refused.

A code point nobody enumerated therefore **refuses**. That is the opposite of
the failure mode a permissive mapping has, where a code point nobody enumerated
is silently accepted and may or may not be confusable with a denied name.

### Why a restriction-level screen would not be enough

Agent Harbor screens _other_ identifiers — Mode B tool names, for instance —
with a Unicode restriction-level test rather than an ASCII-only rule, so it is
fair to ask why connector hosts do not get the same treatment. The answer is
measured rather than asserted.

A restriction-level test refuses an identifier that _mixes_ scripts, which stops
the common homograph: a mostly-Latin name with one Cyrillic letter in it. It
admits a name written entirely in one script. Among the names Agent Harbor
denies as internal, `local` — and therefore the `.local` suffix — can be written
**entirely in Cyrillic**, with every letter a visual lookalike of its ASCII
counterpart. A restriction-level screen admits that spelling; a human reviewer
cannot tell it from `local`; and because it is a different name, the internal-name
deny-list does not match it.

The ASCII-only rule refuses it on the first non-ASCII code point. That is the
trade, and it is why this rule is not an oversight carried forward.

### If the restriction blocks you

Give the connector endpoint an ASCII hostname under a domain you have already
verified. The endpoint's host does not have to be the one your users see; it has
to be the one Agent Harbor dials.

## Two tool names differing only by an accent are both registrable

<!-- cSpell:ignore cafe confusables -->
<!-- cSpell:ignore rnanifest -- a DELIBERATE homograph of `manifest`: this
     section demonstrates the pair the derived fold table refuses, so the `rn`
     spelling must render as itself. -->

**The rule:** two tool names in one manifest that differ only by an accent are
both registrable.

This one does not refuse you, which is why it is written down. If you declare
`cafe-tool` and `café-tool` in the same tool manifest, **both** are accepted and
both are shown on the consent screen. Agent Harbor will not tell you that one
looks like the other, and a user reading the screen has to tell them apart
themselves.

Concretely, for two tool names in one manifest:

| The pair                           | Outcome                                   |
| ---------------------------------- | ----------------------------------------- |
| `cafe-tool` + `café-tool`          | both registered, no warning               |
| `read_doc` + `read_docs`           | both registered, no warning               |
| `cafe-tool` + `cafe-to0l`          | **refused** — `0` and `o` are confusable  |
| `manifest-tool` + `rnanifest-tool` | **refused** — `rn` and `m` are confusable |
| `cafe-tool` + `cafe-tool`          | **refused** — duplicate name              |

### Why the accented pair is accepted and the `0`/`o` pair is not

Tool names are screened with Unicode's own confusable data (UTS-39
`confusables.txt`), which answers one question: _would a reader mistake these two
strings for each other at a glance?_ By that measure `0` and `o` are confusable
and are folded together, and so are `rn` and `m`. An acute accent is **visible**,
so `café` and `cafe` are not confusable under that standard and are not folded.

An earlier version of Agent Harbor stripped accents with a hand-written table and
would have refused the pair. That table was replaced because hand-written tables
omit things: the one that stripped accents was also missing the `m` → `rn` row,
so `rnanifest-tool` _was_ registrable beside `manifest-tool` — a far more
convincing impersonation than an accent. The derived table cannot have that gap,
and the price of using it is the accented pair you see above.

### What this means for you

If two of your tool names differ only by an accent, nothing stops you shipping
them, and nothing will warn you later. Decide whether a user can tell them apart
on a consent screen, and if the answer is no, rename one. Agent Harbor
deliberately does not flag near-miss tool names for review in this release: the
pairs it would flag include legitimate ones like `read_doc` beside `read_docs`,
and a review queue full of those is a review queue nobody reads.
