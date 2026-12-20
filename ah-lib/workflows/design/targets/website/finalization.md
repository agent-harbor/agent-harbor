Deconstruct the winning prototype into the project substrate's components — React, SolidJS,
Next.js, or whatever the project actually uses.

Hook up the dynamic state, routing, and interactivity that were stubbed out during
prototyping.

Then verify: the migrated version must match the visual fidelity of the raw HTML/CSS
prototype. A migration that quietly loses spacing, type scale, or a transition has failed,
however clean the component tree looks. The state, routing and interactivity you hooked up
are tested the way the project tests its UI, and those tests are committed with the
implementation (`guides/Visual-Design-Iteration.md`, "When to Stop Iterating").
