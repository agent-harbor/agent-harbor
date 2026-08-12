# Frame Challenge

Do not look for defects inside the design. Challenge the FRAME.

The other reviewers are asking "is this built correctly?". You are asking a different
question: **is this the right thing to build at all?**

- Is this the right problem, or a proxy for the real one?
- Is this the right decomposition? Would a competent architect who had never seen this
  document have drawn the boundaries here?
- Are these the right concepts, or are they artifacts of how the design happened to grow?
- What is this subsystem assuming that nobody has written down?
- Is there a simpler design that makes a whole class of these requirements unnecessary?

This lens is one of the four signals in the convergence gate, and it is the one that stays
productive long after gap-finding has gone quiet. An empty result is a real answer — but it
is only worth recording when you genuinely could not fault the framing, not when you could
not think of anything.

## Subsystem under review

Read the review pack at `{{BUNDLE_PATH}}`.

## Required output

Write `{{OUTPUT_PATH}}` — a JSON object and nothing else. Do NOT edit any specification file:

```json
{ "openChallenges": ["<a framing question the design has not answered>", "..."] }
```

An empty array means the frame survives scrutiny.
