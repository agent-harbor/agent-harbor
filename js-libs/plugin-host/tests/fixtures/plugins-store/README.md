# plugins-store

<!-- cspell:words nogrant -->

Fixture plugins for the `timeseries` and `storage` capabilities (PF-AREQ6,
PF-AREQ7; `tests/timeseries-capability.test.ts`, `tests/plugin-storage.test.ts`).

Each plugin runs `probe.mjs`: it registers one panel, `panel`, and answers a
`contribution/event` of type `action` and name `op`, whose `value` is a JSON
request, by calling the capability and pushing one web frame:
`<p data-tenant data-scope data-seq data-result>` with the JSON answer, or
`data-error` with the refusal code.

| Plugin          | Declares                                   |
| --------------- | ------------------------------------------ |
| `store-probe`   | `"timeseries": true`, `"storage": ["dir"]` |
| `store-other`   | the same, under another plugin id          |
| `store-nogrant` | `"data": ["read"]` only                    |
| `store-shared`  | both, with a shared-tier panel             |

Requests: `{ "op": "append", "series", "points" }`,
`{ "op": "query", "series", "query" }`, `{ "op": "dir" }` and
`{ "op": "write", "name", "text" }` (writes a file into the storage directory
and answers its path).
