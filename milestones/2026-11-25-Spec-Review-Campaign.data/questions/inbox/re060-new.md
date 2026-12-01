<!-- cspell:ignore blocktracer -->

# New questions (reconcile re060)

No row in `questions/index.tsv` asks either of these decisions. I checked by decision against every row that names BlockTracer, source or debug artifacts, finality, forks, segments or immutable caching. The nearest rows are Q-603, Q-604 and Q-877, and they ask other things.

## new:1: Before a range is final, how does BlockTracer keep a fork's address history out of a URL cached as immutable? (codetracer-pm)

`Static-Site-Architecture.md` §2.2 and `Pipeline-Architecture.md` §5.4 say that data referencing a non-final block is never cached as immutable. But §2.9 and §3.4 publish `/d/{chain}/seg/**` at an address+range URL with `1y immutable` before the range is final, so two forks share one URL. Which mechanism should §2.9, the cache table in `Publishing-And-Caching.md` and §3.4 specify?

- Finding: r5ct bt-5, cluster `cov-codetracer-specs-spec-blocktracer-s2`, "Address segments have no fork identity before finality". It holds (contradiction, medium). It was filed `open` as `issues/2026-11-29-blocktracer-caches-an-address-segment-as-immutable-at-a-range-url-before-the-range-is-final-so-two-forks-share-one-url.md` (codetracer-pm `451001e7`, on `latest`). No spec commit.
- Options:
  - (a) Keep provisional address deltas inside the generation until the range is final.
  - (b) Address segment bodies by content digest, and list them by digest in each generation.
- Report (`reports/r5ct/report.md`, Proposed amendments): "**bt-5, `Static-Site-Architecture.md` §2.2, §2.9, §3.4 and the cache table in `Publishing-And-Caching.md`.** Either keep provisional address deltas inside the generation until the range is final, or address segment bodies by content digest. Which one is a design choice, and it changes the publisher."
- Record § Expected: "How (provisional deltas held inside the generation until the range is final; or segment bodies addressed by content digest and listed by digest in each generation) is the fix's choice; §2.9, the cache table and §3.4 then state it."

## new:2: What evidence binds a bundle's source map, ABI and storage layout to the deployed code, for each chain family? (codetracer-pm)

`Threat-Model.md` §8.13 and BT-07 require debug artifacts to be validated against the deployed code. `Source-Resolution.md` §4 checks only bytecode and metadata hashes, so a matching bundle can carry a mismatched source map, ABI or storage layout. Should the spec require a sandboxed rebuild for every family, and what does each non-EVM family accept in its place?

- Finding: r5ct bt-2, cluster `cov-codetracer-specs-spec-blocktracer-s2`, "Source verification can accept unrelated source and debug information". It holds (gap, medium). It was filed `open` as `issues/2026-11-29-blocktracer-source-validation-checks-bytecode-and-hashes-and-nothing-binds-a-bundles-source-map-abi-or-storage-layout-to-the-deployed-code.md` (codetracer-pm `7beaecbd`, on `latest`). No spec commit.
- Options:
  - (a) Every family: show an artifact only when it is the output of a sandboxed build of the bundle's sources whose runtime code matches the deployed code. Families that cannot rebuild show no artifact.
  - (b) EVM: rebuild, as in (a). Each non-EVM family gets its own named evidence rule in §4's outcome table.
  - (c) Accept the bundle's own claimed hash for non-EVM families, and label those artifacts unverified.
- Report (`reports/r5ct/report.md`, Proposed amendments): "**bt-2, `Source-Resolution.md` §4.** Show a source map, ABI or storage layout only when it is the output of a sandboxed build of the bundle's sources, and that build's runtime code matches the deployed code. Accept a source file only when its bytes match the digest the matched metadata commits to. The EVM implementation already recompiles (`tools/chain/eth-source-recompile.mjs`). The non-EVM rows, which compare against a hash the bundle claims, need a per-family answer, so I left the text alone." The report lists this under "Proposed amendments (not made: I am not confident of the right design)".
