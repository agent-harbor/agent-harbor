<!-- cspell:ignore ctfs -->

# New questions

## H1's out-of-turn split: how does the address reach the bucket split out of turn? (from Q-976)

- **Question.** Q-976's chain cap says an insert that would lengthen bucket `b`'s chain past `max_chain`
  blocks "splits that bucket at once", but linear hashing's address (`hk mod 2^L`, or `mod 2^(L+1)`
  below `p`) reaches a bucket's split image only after `p` has passed it, so the entries an out-of-turn
  split moves cannot be found. Which mechanism does H1 use?
- **Options.**
  1. _Per-bucket split depth._ The bucket block's reserved bytes 2-7 carry the depth to which that
     bucket was split out of turn; the address, after the usual computation, follows the depth up
     (`hk mod 2^(d+1)`) while the bucket says it was split further, and an in-turn split of such a
     bucket only advances `p`. Cost: a lookup may read one block more per out-of-turn level; the bucket
     member becomes sparse (images at `b + 2^d` beyond `nb`).
  2. _Cap by forcing in-turn splits._ The cap triggers splits at `p` until `p` passes `b`. Cost: no
     longer bounded per insert (up to `2^L` splits), so it does not meet the decision's bound.
  3. _Overflow past the cap goes to a secondary per-bucket structure_ (e.g. an H4 fill-once trie
     hanging off the bucket). Cost: a second layout in H1 and in every reader.
- **Recommendation.** Option 1: the only one that keeps "no insert moves more than `max_chain`
  blocks" with the existing block layout.
- **Evidence.** codetracer-trace-format-spec `eb50092` `ctfs-keyed-families.md` §5.8.4 (Address;
  Insert step 1) and the issue record
  `issues/2026-11-30-h1-writers-hash-unkeyed-and-cap-no-chain-so-an-insert-has-no-worst-case-bound.md`
  § "Not yet designed". Public repository: the answer's follow-up cites only public documents.
