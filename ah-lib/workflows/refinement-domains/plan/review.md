## What you are looking for

A **coherence gap** is a place where this milestone plan cannot be executed as written.

You are probing for COHERENCE, not soundness of the design and not completeness of the
feature set. The four things that make a plan executable:

- **Dependency soundness** — every milestone's prerequisites are earlier in the plan, and no
  two milestones depend on each other.
- **Verification coverage** — every deliverable has a verification bullet that would actually
  fail if the deliverable were absent.
- **Priority ordering** — the plan does not spend early milestones on work that later
  milestones invalidate.
- **Goal coverage** — the stated goal is fully reachable from the milestones listed, with
  nothing load-bearing left implicit.

Grade honestly: inflating severity to look thorough corrupts the coherence signal this
review feeds.
