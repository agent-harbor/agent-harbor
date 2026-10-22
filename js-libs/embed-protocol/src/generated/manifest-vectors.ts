// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// GENERATED FILE — DO NOT EDIT BY HAND.
//
// Rendered from `third_party::manifest::vectors` by:
//     cargo run -p ah-platform-api \
//     --example dump_third_party_contract
//
// The outcomes here are MEASURED by the Rust parser, not restated. The
// TypeScript transcription in `../manifest.ts` shares no code with it,
// so a test that reaches the same outcome for every input below is a
// genuine differential rather than a function compared with itself.

/** What a vector's input parses to. */
export type ManifestVectorOutcome =
  | { readonly outcome: 'accepted'; readonly canonical: string; readonly hash: string }
  | { readonly outcome: 'rejected'; readonly class: string };

/** One conformance vector. */
export interface ManifestVector {
  readonly id: string;
  readonly description: string;
  readonly input: string;
}

/** Every conformance vector, with the outcome the Rust parser measured. */
export const MANIFEST_VECTORS: readonly (ManifestVector & ManifestVectorOutcome)[] = [
  {
    id: 'accepted_one_tool',
    description: 'the positive control: one tool, every security field explicit',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"read_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'accepted',
    canonical:
      '{"schema_registry_version":1,"tools":[{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"read_doc","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}}]}',
    hash: '15eff6a5354a9110acda8e8f873e4ac65bdf42d61d2aec0e886d00dda3cf55a8',
  },
  {
    id: 'accepted_two_tools_unsorted',
    description:
      'tools sent out of order: the canonical form sorts them, so this must produce the same bytes as `accepted_two_tools_sorted`',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"write_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"read_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'accepted',
    canonical:
      '{"schema_registry_version":1,"tools":[{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"read_doc","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"write_doc","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}}]}',
    hash: '4176b3acc31c02f62457adbc14a781f4f94772953545ca4475ad6490e334e7ed',
  },
  {
    id: 'accepted_two_tools_sorted',
    description: 'the same manifest, sent in canonical order',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"read_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"write_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'accepted',
    canonical:
      '{"schema_registry_version":1,"tools":[{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"read_doc","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"write_doc","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}}]}',
    hash: '4176b3acc31c02f62457adbc14a781f4f94772953545ca4475ad6490e334e7ed',
  },
  {
    id: 'accepted_whitespace_and_member_order',
    description:
      'the same one-tool manifest with whitespace and reordered members: two spellings of one manifest must canonicalize identically',
    input:
      '{\n  "tools" : [ { "idempotent" : true ,\n  "max_result_bytes" : 65536 ,\n  "egress_class" : "provider-only" ,\n  "read_write_class" : "read" ,\n  "schema" : { "additionalProperties" : false , "required" : [ "id" ] , "properties" : { "id" : { "type" : "string" } } , "type" : "object" } ,\n  "name" : "read_doc" } ] ,\n  "schema_registry_version" : 1\n}',
    outcome: 'accepted',
    canonical:
      '{"schema_registry_version":1,"tools":[{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"read_doc","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}}]}',
    hash: '15eff6a5354a9110acda8e8f873e4ac65bdf42d61d2aec0e886d00dda3cf55a8',
  },
  {
    id: 'accepted_greek_single_script_name',
    description:
      'a single-script Greek tool name: the character screen admits it and UTS-39 section 5.2 Single Script is satisfied, so the restriction level does not fire',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"\u03b1\u03b2\u03b3","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'accepted',
    canonical:
      '{"schema_registry_version":1,"tools":[{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\u03b1\u03b2\u03b3","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}}]}',
    hash: 'c4889cdefa62b79705d4bba2a3af3dc1240980c179fd5dbeaa8602463835adf0',
  },
  {
    id: 'accepted_every_screened_script',
    description:
      "ONE manifest carrying a tool name in each of the eleven scripts the screen admits, of which M14 refused eight outright. One vector rather than eleven because its canonical bytes carry every name verbatim AND pin the tool ORDER across scripts: the canonical document sorts tools by name in UTF-8 byte order, which is code-point order, and JavaScript's default string comparison is UTF-16 code-unit order. The two coincide here only because the identifier domain admits nothing in U+E000..=U+FFFF -- a fact about a derived table, so the TypeScript side sorts by code point explicitly and asserts the premise rather than inheriting it",
    input:
      '{"schema_registry_version":1,"tools":[{"name":"read_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\u03b4\u03b9\u03b1\u03b2\u03ac\u03b6\u03c9","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\u0447\u0442\u0435\u043d\u0438\u0435","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\u8aad\u66f8","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_\u8aad\u3080","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\u30d5\u30a1\u30a4\u30eb","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\uc77d\uae30","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\u0642\u0631\u0627\u0621\u0629","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\u05e7\u05e8\u05d9\u05d0\u05d4","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\u092a\u0922\u0928\u093e","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\u0e2d\u0e48\u0e32\u0e19","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'accepted',
    canonical:
      '{"schema_registry_version":1,"tools":[{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"read_doc","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"tool_\u8aad\u3080","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\u03b4\u03b9\u03b1\u03b2\u03ac\u03b6\u03c9","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\u0447\u0442\u0435\u043d\u0438\u0435","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\u05e7\u05e8\u05d9\u05d0\u05d4","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\u0642\u0631\u0627\u0621\u0629","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\u092a\u0922\u0928\u093e","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\u0e2d\u0e48\u0e32\u0e19","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\u30d5\u30a1\u30a4\u30eb","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\u8aad\u66f8","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}},{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"\uc77d\uae30","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"id":{"type":"string"}},"required":["id"],"type":"object"}}]}',
    hash: '69e477708ee5c6c8797461397c61215adb15297c3c42d9ee3a5a04c3757309ee',
  },
  {
    id: 'rejected_duplicate_key',
    description: "the spec's own attack: `egress_class` declared twice, benign then site-writeback",
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{},"read_write_class":"read","egress_class":"none","egress_class":"site-writeback","max_result_bytes":16,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'duplicate_key',
  },
  {
    id: 'rejected_remote_ref',
    description: 'a `$ref` at the top of a schema',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{"$ref":"https://evil.test/s.json"},"read_write_class":"read","egress_class":"none","max_result_bytes":16,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'semantics',
  },
  {
    id: 'rejected_nested_ref',
    description:
      "a `$ref` one level down, inside a property's own schema \u2014 the case a top-level-only check passes",
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{"type":"object","properties":{"id":{"$ref":"https://evil.test/id.json"}}},"read_write_class":"read","egress_class":"none","max_result_bytes":16,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'semantics',
  },
  {
    id: 'rejected_prototype_property',
    description: 'a schema property named `__proto__`',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{"type":"object","properties":{"__proto__":{"type":"string"}}},"read_write_class":"read","egress_class":"none","max_result_bytes":16,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'semantics',
  },
  {
    id: 'rejected_unsupported_schema_keyword',
    description: 'a keyword the grammar does not carry, so nothing would enforce it',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{"type":"string","pattern":"^a+$"},"read_write_class":"read","egress_class":"none","max_result_bytes":16,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'semantics',
  },
  {
    id: 'rejected_missing_egress_class',
    description: 'a missing security-relevant field: a rejection, never a default',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{},"read_write_class":"read","max_result_bytes":16,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'missing_member',
  },
  {
    id: 'rejected_unknown_member',
    description:
      'a member nobody declared: ignoring it is how one component reads a field another does not',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{},"read_write_class":"read","egress_class":"none","egress":"site-writeback","max_result_bytes":16,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'unknown_member',
  },
  {
    id: 'rejected_unknown_egress_class',
    description: 'an egress class outside the closed enum',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{},"read_write_class":"read","egress_class":"everywhere","max_result_bytes":16,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'unknown_enum_member',
  },
  {
    id: 'rejected_mixed_script_name',
    description: 'one Cyrillic `a` inside a Latin tool name',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"re\u0430d_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'semantics',
  },
  {
    id: 'rejected_confusable_names',
    description:
      'two single-script names that fold to one skeleton: `ox` in Latin and `\u043e\u0445` in Cyrillic, which the mixed-script rule cannot see',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"ox","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"\u043e\u0445","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'semantics',
  },
  {
    id: 'rejected_case_only_confusable',
    description: 'two names differing only in case',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"Read","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"read","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'semantics',
  },
  {
    id: 'rejected_decomposed_name',
    description:
      'a decomposed accented letter. M14 refused it because its closed repertoire held no combining mark; M27 admits combining marks (Devanagari and Thai need them) and refuses this as NOT NFC, naming the first byte at which the input and its NFC form part. Refused rather than normalized, so only one spelling ever reaches the hash',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"re\u0301ad","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'text',
  },
  {
    id: 'rejected_bidi_override_name',
    description: 'a right-to-left override inside a tool name',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"read\u202ecod","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'text',
  },
  {
    id: 'rejected_non_integer_number',
    description:
      'a fractional `max_result_bytes`: the grammar has no floating-point form because Rust and JavaScript do not serialize one identically',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{},"read_write_class":"read","egress_class":"none","max_result_bytes":16.5,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'non_integer_number',
  },
  {
    id: 'rejected_integer_out_of_range',
    description: 'an integer past `Number.MAX_SAFE_INTEGER`',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{},"read_write_class":"read","egress_class":"none","max_result_bytes":9007199254740992,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'integer_out_of_range',
  },
  {
    id: 'rejected_leading_zero',
    description: '`007` is not JSON, and would also be a second spelling of one value',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{},"read_write_class":"read","egress_class":"none","max_result_bytes":0016,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'malformed',
  },
  {
    id: 'rejected_over_limit_tools',
    description: 'one tool past the tool ceiling',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"tool_0","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_1","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_2","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_3","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_4","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_5","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_6","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_7","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_8","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_9","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_10","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_11","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_12","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_13","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_14","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_15","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_16","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_17","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_18","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_19","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_20","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_21","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_22","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_23","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_24","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_25","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_26","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_27","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_28","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_29","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_30","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_31","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_32","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_33","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_34","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_35","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_36","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_37","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_38","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_39","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_40","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_41","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_42","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_43","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_44","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_45","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_46","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_47","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_48","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_49","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_50","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_51","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_52","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_53","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_54","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_55","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_56","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_57","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_58","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_59","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_60","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_61","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_62","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_63","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_64","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_65","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_66","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_67","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_68","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_69","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_70","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_71","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_72","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_73","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_74","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_75","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_76","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_77","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_78","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_79","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_80","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_81","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_82","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_83","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_84","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_85","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_86","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_87","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_88","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_89","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_90","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_91","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_92","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_93","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_94","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_95","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_96","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_97","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_98","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_99","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_100","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_101","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_102","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_103","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_104","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_105","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_106","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_107","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_108","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_109","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_110","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_111","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_112","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_113","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_114","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_115","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_116","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_117","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_118","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_119","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_120","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_121","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_122","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_123","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_124","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_125","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_126","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_127","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true},{"name":"tool_128","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'too_many_tools',
  },
  {
    id: 'rejected_over_limit_depth',
    description:
      'nesting past the depth ceiling, terminated with garbage a descending reader would reach first',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[,"read_write_class":"read","egress_class":"none","max_result_bytes":16,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'too_deep',
  },
  {
    id: 'rejected_over_limit_string',
    description: 'a string past the string ceiling',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"a","schema":{"type":"object","properties":{"id":{"type":"string","description":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'string_too_long',
  },
  {
    id: 'rejected_empty_manifest',
    description: 'a grant that commits to no tools commits to nothing',
    input: '{"schema_registry_version":1,"tools":[]}',
    outcome: 'rejected',
    class: 'semantics',
  },
  {
    id: 'rejected_unsupported_registry_version',
    description: 'a schema-registry version this parser does not implement',
    input:
      '{"schema_registry_version":3,"tools":[{"name":"read_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'unsupported_schema_registry_version',
  },
  {
    id: 'rejected_trailing_bytes',
    description: 'bytes after the top-level value',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"read_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]} trailing',
    outcome: 'rejected',
    class: 'trailing_bytes',
  },
  {
    id: 'rejected_wrong_type_tools',
    description: '`tools` as an object rather than an array',
    input: '{"schema_registry_version":1,"tools":{}}',
    outcome: 'rejected',
    class: 'wrong_type',
  },
  {
    id: 'rejected_negative_result_bytes',
    description: 'a negative result limit, which is not a size at all',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"t","schema":{},"read_write_class":"read","egress_class":"none","max_result_bytes":-1,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'out_of_range',
  },
  {
    id: 'rejected_lone_surrogate',
    description:
      'a lone LOW surrogate in a `\\u` escape: it has no scalar value, so it is REFUSED rather than replaced with U+FFFD \u2014 substitution is how two parsers produce two strings from one input. The LOW half is deliberate: a lone HIGH surrogate is caught one branch earlier by the `\\u`-must-follow rule and never reaches the scalar-value check, so a high-surrogate fixture tests a different arm than it appears to',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"read_doc","schema":{"description":"\\udc00","type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'malformed',
  },
  {
    id: 'rejected_non_json_whitespace',
    description:
      'a U+00A0 NO-BREAK SPACE between two tokens. JSON whitespace is exactly four characters; a reader that also skipped this would accept a document the other implementation rejects. Note the two sides refuse it for different reasons: the Rust reader is byte-oriented and never sees a lone 0xA0 at a character boundary, while the TypeScript reader compares code points and refuses it directly',
    input:
      '{"schema_registry_version":1,\u00a0"tools":[{"name":"read_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'malformed',
  },
  {
    id: 'accepted_property_name_needing_escapes',
    description:
      'a schema property named `a"b\\c`: both characters are admitted and both need escaping in the canonical form, so this pins that object KEYS go through the same escaper as string values. A writer that emitted keys raw would produce canonical bytes that are not valid JSON at all',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"read_doc","schema":{"type":"object","properties":{"a\\"b\\\\c":{"type":"string"}},"required":["a\\"b\\\\c"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}]}',
    outcome: 'accepted',
    canonical:
      '{"schema_registry_version":1,"tools":[{"egress_class":"provider-only","idempotent":true,"max_result_bytes":65536,"name":"read_doc","read_write_class":"read","schema":{"additionalProperties":false,"properties":{"a\\"b\\\\c":{"type":"string"}},"required":["a\\"b\\\\c"],"type":"object"}}]}',
    hash: '64ef596fb29fc1d6809ecc72d26cc7e8547f8ff9473c9f0d54ffa6a11e944b5e',
  },
  {
    id: 'rejected_result_limit_too_large',
    description:
      'a declared result limit above the platform ceiling: a declared limit is what the user consents to',
    input:
      '{"schema_registry_version":1,"tools":[{"name":"read_doc","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":1048577,"idempotent":true}]}',
    outcome: 'rejected',
    class: 'semantics',
  },
];
