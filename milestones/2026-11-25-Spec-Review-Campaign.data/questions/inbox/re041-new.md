<!-- cspell:ignore bootevt ledgered -->

# New questions (confirm-re041, 2026-11-30)

No existing entry in `questions/index.tsv` covers these three. Each finding holds (in part), and its report says the ideal design is not settled.

## new:1 — codetracer-pm: normative schema for `bootevt.bin` V3–V6 slot classes

**Question.** `bootevt.bin` slot classes are carried in high protect bits (27–31) that were added without a version bump. Only landing memos and Kernel-Picked-Addresses describe them; `MCR-Portable-Trace-Format.md` defines V1/V2 and the V7 tail. Should the normative format define them as a one-of kind field, or with a format version bump? It must also state class exclusivity and how the sidecar is bound to the event stream and run.

**Options.**

1. A one-of slot-kind field in a new layout version: exclusivity holds by construction, and old readers refuse it by version.
2. A version bump that keeps the bit flags but requires exactly one class bit to be set and a run binding. Smaller change, and exclusivity becomes a validation rule.
3. Leave it to the memos. The consumers that misapplied entries are retired from native stage-0 replay (below the bar).

**Finding.** batch d029 F25 (`cov-codetracer-specs-spec-recording-backends-part-4`, "version checks also do not bind the sidecar to the event stream or exe…"), held in part, low, below the bar.

**Report, quoted** (`reports/d029/report.md`): "**F25** — `MCR-Portable-Trace-Format.md` defines no V3–V6 `bootevt.bin` slot schema (class bits 27–31, exclusivity, run binding). The ideal schema is a design choice: a one-of kind field vs. a version bump."
`checks.json` gap_record: "proposed amendment only (normative bootevt.bin V3-V6 slot schema; design not settled)".

## new:2 — codetracer-pm: replay policy per `IoControlCode` for device-state-changing IOCTLs

**Question.** Today every `NtDeviceIoControlFile`/`NtFsControlFile` replays as pure-consume. That is consistent while nothing downstream is live, but it cannot recreate an IOCTL that changes device state. Should the Windows replay contract give each IOCTL class its own replay policy (pure observation, state recreation, asynchronous, unsupported), and if so, which policy is the default for an unknown code?

**Options.**

1. A per-`IoControlCode` policy table in `MCR-Emulator-Replay-Contract-Windows.md`, where an unknown code is refused (fail closed).
2. A per-code table where an unknown code stays pure-consume, with a diagnostic.
3. Keep pure-consume for all IOCTLs until a fixture exercises real device I/O (the deferral in `MCR-Emulator-Target-Architecture.milestones.org`), and say so in the contract.

**Finding.** batch d030 F15 (`cov-codetracer-specs-spec-recording-backends-part-4`, "mcr stage0 mw91 j 6 landing md … generic ioctl pure consume …"), held in part, clears the bar. The warning-output part is filed: codetracer-pm `issues/2026-11-30-windows-device-io-control-captures-output-only-on-status-success-and-drops-warning-partial-output.md` (5600847b).

**Report, quoted** (`reports/d030/report.md`): "**F15:** a per-`IoControlCode` replay policy (pure observation, state recreation, asynchronous, unsupported) for IOCTLs that change device state. Today every IOCTL is pure-consume, which is consistent while nothing downstream is live. The ideal design is not clear enough to write."

## new:3 — reprobuild-pm: authorization for a hosted multi-tenant binary cache, or narrower launch copy

**Question.** The launch copy promises "branch-scoped write namespaces", and no spec defines authorization for a hosted multi-tenant cache (tenant, repository and namespace scoping for read, list and delete, revocation, repository transfer). Should `spec/Binary-Caches.md` define that model, or should the launch copy stop promising it until it does?

**Options.**

1. Specify it. Widen `spec/Binary-Caches.md` § Open Questions ("exact signing and trust policy for cache entries") into a multi-tenant authorization section that includes branch-scoped write namespaces.
2. Narrow the copy. Remove "branch-scoped write namespaces" from `Marketing/Reprobuild-Website-Launch-Copy.md` until a spec defines them. The deployed cache is single-tenant.

**Finding.** batch d031 F01 (`cov-reprobuild-specs-misc-part-1`, "reprobuild website launch copy md 2 2 2 4"), held in part, below the bar, not ledgered.

**Report, quoted** (`reports/d031/report.md`): "F01, `spec/Binary-Caches.md` § Open Questions: widen "exact signing and trust policy for cache entries" to cover tenant, repository and namespace authorization for a hosted multi-tenant cache, including read, list and delete permissions, revocation, and repository transfer. "Branch-scoped write namespaces" appears only in the launch copy. Either the cache spec defines them, or the copy stops promising them."
`checks.json` reason: "Proposed amendment in report; no edit (design not clear)."
