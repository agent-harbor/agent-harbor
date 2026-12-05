Deconstruct the winning prototype into the project substrate's components — React, SolidJS,
Next.js, or whatever the project actually uses.

Hook up the dynamic state, routing, and interactivity that were stubbed out during
prototyping.

Then verify both:

- The migrated version matches the visual fidelity of the raw HTML/CSS prototype. A
  migration that quietly loses spacing, type scale, or a transition has failed, however
  clean the component tree looks.
- Every route, control and state change hooked up here works as the brief and the
  project's specs describe it. The prototype stubbed them out, so it is not their
  reference: drive each one in the running page, through the project's own tests where
  they exist, and confirm its outcome.
