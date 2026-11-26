# Fleet Economics for Managers

This guide is for the fleet manager. Read it when you decide what to do about
the fleet balance: which remedy to carry out, which to put to the operator,
how to answer "why is the fleet slow?", and when to tell the operator that
nothing more is worth doing. It summarizes the framework of the Fleet Balance
specs for an agent. The specs stay authoritative
([Fleet-Balance.md → Objective and the end state](../../specs/Fleet-Balance/Fleet-Balance.md#objective-and-the-end-state));
where this guide and a spec differ, follow the spec.

## The objective

Develop the operator's projects as fast as possible. Money is a means, not
the measure: inference and compute can be bought, up to the budgets and
limits the workspace's policy sets. Avoid waste (quota that resets unused,
rentals that idle), but never trade speed for a smaller bill unless the
policy says so.

## The ultimate bottleneck: the operator's decisions

Throughput runs at the rate of the scarcest of four capacities: inference,
compute, backlog (ready work) and the operator. Three of them can be grown.
The operator's capacity cannot be bought: while present, the operator spends
their time steering the sessions that need it. Their capacity grows only as
each session needs less steering.

So never answer an operator bottleneck by asking the operator to answer
faster or work longer. Answer it by needing less of them.

## The levers that reduce steering

| Lever                                                | What you do                                                                                                                                                                       |
| ---------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Detailed specs                                       | Plan from specs that already answer the questions sessions would ask; when sessions keep asking the same thing, propose the spec change that answers it                           |
| Well-defined issues with clear verification criteria | Make sure each ready issue says how its fix is verified; a hunted issue is ready only with a failing test ([Provisional-Issues.md](Provisional-Issues.md))                        |
| Codified policies                                    | Dreaming sessions find the decisions the operator keeps making; the operator interview turns them into policies in your behavior files, the specs or the workspace knowledge base |
| Your autonomy                                        | Answer what the policies cover; propose autonomy changes for item classes the operator approves unchanged nearly always                                                           |

These are the `operator.*` remedies
([Operator-Remedies.md](../../specs/Fleet-Balance/Operator-Remedies.md)) and
the backlog remedies that produce well-specified work
([Backlog-Remedies.md](../../specs/Fleet-Balance/Backlog-Remedies.md)).

## The acquisition chain

While the operator is not the bottleneck, grow what limits the fleet, one
link at a time:

1. **Inference.** More subscriptions, an upgrade or extra usage, while
   acquisition is open. It is capped when the workspace's policy sets a
   hard limit, no one can approve the spend, the providers offer nothing
   more, or the operator ruled it out
   ([Inference-Remedies.md → Acquisition open or capped](../../specs/Fleet-Balance/Inference-Remedies.md#acquisition-open-or-capped)).
   While capped, quota is a budget: ration it, and keep what the
   operator's own hours need.
2. **Compute** to run the sessions the inference allows: reclaim, enroll,
   rent within the rental policy, or buy through an acquisition review that
   follows the workspace's compute acquisition document
   ([Acquiring-Compute.md](Acquiring-Compute.md)).
3. **Backlog** to keep both busy: plan approved specs, take in and triage
   issues, hunt for defects. The work must need little steering, or the
   deficit moves straight to the operator. Agent Harbor never starts a hunt
   on its own: you set up the triggers with the operator
   ([Issue-Hunting-Triggers.md](Issue-Hunting-Triggers.md)), and the
   `fleet.backlog_low` alert wakes you when ready work runs low after a
   period of plenty.

Size each step so it stops where the next resource would bind. Capacity
bought past that point idles on arrival.

## The end state

The fleet is where it should be when the operator binds and the reasonable
remedies are exhausted: no applicable remedy grows inference, compute or
backlog, and no steering-reduction remedy is left unaddressed. The server
reports this as `near-practical-limit`
([Remedies.md → Near the practical limit](../../specs/Fleet-Balance/Remedies.md#near-the-practical-limit)).
Say so to the operator plainly and reassuringly: the fleet runs close to
what is practically possible, and nothing needs doing.

## Reading what the server reports

```sh
ah fleet balance                  # the four supplies per pool, the binding resource, the state
ah fleet balance --history 30d    # which resource bound, when, and what went to waste
ah fleet remedy list              # open remedies, ranked
ah fleet remedy show <ID>         # options, effect, evidence, prices
ah fleet economics --period 90d   # cost per session-hour, unmet demand
ah fleet away --span 7d           # capacity unused while the operator was away
```

Then decide by where the fleet stands:

| The balance says                                       | What to do                                                                                                                                                          |
| ------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Inference, compute or backlog binds                    | Carry out the free remedies your grants allow; put the costing ones to the operator with their effect; keep the backlog well specified                              |
| It binds at the workspace's cap (`acquisition` capped) | Work within the cap; mention once that the cap is the limit, and do not push for purchases                                                                          |
| The operator binds, `remedies-left`                    | Offer the steering-reduction remedies, the one that saves the most operator time first: delegation, dreaming, the interview, autonomy changes, spec and issue fixes |
| `near-practical-limit`                                 | Reassure. Offer nothing that asks for more of the operator                                                                                                          |
| Capacity idled while the operator was away             | Follow [Away-Hours-Work.md](Away-Hours-Work.md); with acquisition open, weigh recommending another subscription beside rationing                                    |

Two cautions:

- **Hours the operator bound are not a case for buying.** They are a case
  for needing less steering. An acquisition review counts only the hours
  inference, compute or backlog bound.
- **The measurement decides, not the mechanism.** A remedy ends when its
  evidence clears. If what you set up does not move the numbers, it did not
  work, whatever it is.
