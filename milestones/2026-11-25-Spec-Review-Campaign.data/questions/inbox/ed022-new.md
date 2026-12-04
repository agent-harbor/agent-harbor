<!-- cspell:ignore Getentropy Getrlimit bsdthread ctfs getentropy getrlimit recint -->

# New questions (confirm-ed022, 2026-11-30)

## Follow-up to Q-944: what happens to the recorder-internal band's other entries, and to stub pages?

Project: codetracer-pm. Raised while applying Q-944. Severity: medium. No finding in `candidates.json` is held by it.

**Question.** The answer to Q-944 settles the recorder's _memory_: its heap and allocation regions live in the reserved
area, and replay does not serve them from recorded results (applied: codetracer-pm `8c59e7d5`, `3ebdab59`, `87b35a57`,
`692ff8cc`). But the macOS `.recint_band` holds every svc the shim issues at hook depth, not only mappings, and stub
pages are placed at kernel-picked VAs by rule, so two parts are still open: (1) how are the band's non-memory entries
(the recorder's own `write`, `open`, `close`, `getrlimit`, `getentropy`, `sigaction`, `mkdir`, `shm_open`,
`bsdthread_create`, Mach traps) served, and matched to the thread that issued them; (2) where do detour stub pages
go, given that a stub must sit within branch range of its patch site?

**Options for (1).**

- **A. Keep the band and bind each entry to its issuing thread** (Q-944's original option 1): an entry with a thread id
  matches only that thread, in its own band order; an entry with no thread id matches only while one recorder thread
  has used that site. A small replay change.
- **B. Put each recorder-internal call into the issuing thread's own stream, marked internal.** The band and its
  thread question go away; this changes the container format.
- **C. Make the recorder issue none of them after bootstrap** (the "avoid it" approach the operator applied to
  memory): calls whose results the recorder needs are made before the bootstrap capture, and the rest are removed.
  Largest change; some calls (the trace writer's `write`, its thread's creation) may have no pre-bootstrap form.

**Options for (2).**

- **A. Stubs stay at captured kernel-picked VAs** and are materialised there on replay, as today
  (`MCR-Bootstrap-Determinism.md` §1A.9.4 row 7; `MCR-Emulator-Replay-Contract.md` "the recorder's own stub regions").
- **B. Stub pages are reserved deterministically**: near each patched image, at an address the recorder computes from
  recorded state and maps fixed, so replay recreates them by running the same code and needs no recorded result.
- **C. Stubs move into the one reserved region**, and detours that cannot reach it use a longer (indirect) tier.

**Evidence.**

- codetracer-native-recorder `origin/agents` @ 2c6ad9450, `ct_emulator/src/ct_emulator/ctfs_bridge.nim`: the comment
  above `recintBandHeadMatches` (`:36600-36606`): "The record side captured every svc the injected shim issued at hook
  depth>0 into `.recint_band` ... whatever its TYPE"; band arms for `BsdThreadCreate` (`:37869`), `BsdSigaction`
  (`:37997`), `BsdShmOpen` (`:38065`), `BsdFtruncate`, `BsdMkdir`, `BsdOpen`, `BsdClose`, `BsdGetrlimit`,
  `BsdGetentropy`, `BsdMmap` (`:38667`) and Mach traps −15, −16, −21, −47.
- `MCR-Bootstrap-Determinism.md` §1A.9.7: "the capture/serve stubs those patches target at their **captured**
  kernel-picked VAs (§1A.9.4 row 7)"; `MCR-Emulator-Replay-Contract.md` (State-Recreation Primitives): a detour
  patcher's tier selection "is a pure function of the distance between a site and a kernel-chosen stub VA".
- The operator's Q-944 answer speaks of dynamic memory only ("We tend to instantiate a separate heap for the recorder
  which is placed in a reserved area"); the broker's note "retires the recorder-internal band" assumed the band held
  only mappings.
