# TL;DR — Amp “A Codebase by an Agent for an Agent” vs Agent Harbor
- Agents navigate code via learned priors; conventional names/layout make “guess where it is” work.
- Human “taste” renames can cause agent thrash (e.g., agent expects `present()` but finds `swapScreens()`), increasing loops/tokens.
- Letting the agent choose naming/structure can yield a codebase it can extend faster and more correctly—even without docs or fitting in one context window.
- The resulting code may look stylistically “weird” vs the rest of the repo, but can still be highly productive if it compiles and passes verifiers.
- Recognizable patterns (e.g., Flutter-like architecture) give the agent anchors across languages and edits.
- AH takeaway: minimize unforced renames/moves during agent work; when unavoidable, persist rename/move maps as artifacts for continuity/time-travel.
- Product angle: “agent-owned modules” with strict verifiable boundaries (tests/APIs) can balance maintainability with agent throughput.
