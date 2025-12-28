# TL;DR — danB on call-stack context vs Agent Harbor
- The “compaction problem” is often downstream of a bad harness abstraction: linear chat logs.
- Engineering progress is hierarchical (call stack): push subtasks, pop when done.
- Representing context as a call stack / flame graph keeps the active frame “hot” and reduces lossy global compaction.
- Completed frames can be archived as concise “return values” (what changed + why + verifier results).
- danB argues you need an intelligent meta-agent to manage this dynamic stack (not static if/else).
- AH fit: time-travel snapshots + artifacts are the right substrate to attach frame state and replay/branch per subtask.
- AH opportunity: add a task-stack/graph model + UI flame-graph view alongside the timeline to make long runs debuggable.
