# Licensing

License names used in this document are as per [SPDX License List](https://spdx.org/licenses/).
The default license for this project is [AGPL-3.0-only](LICENSE).

## Integration surface: Apache-2.0

The **integration surface** — the parts third parties build against — is
licensed under [Apache-2.0](http://www.apache.org/licenses/LICENSE-2.0)
instead, so that building against Agent Harbor does not place a licence
obligation on the integrator. `public-repo/README.md` states the same split
model for the published repository; this section is the per-package register of
it, because the default above is otherwise the only thing a reader finds.

Each of these carries its own `LICENSE` file and Apache-2.0 SPDX headers:

| Package                   | Why it is on the integration surface                                                                                                                                                                                                                                                                                                                                          |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `js-libs/rest-client/`    | The TypeScript REST client SDK.                                                                                                                                                                                                                                                                                                                                               |
| `js-libs/embed-protocol/` | The SDK ↔ embed `postMessage` protocol (TPWI M11). Role-neutral and dependency-free by design: both the third-party site's page and the platform-served embed import it, and `src/protocol.ts` records why neither party may own it. A protocol whose receiving side an integrator cannot read is not auditable, and nothing in the package is commercially differentiating. |
| `js-libs/embed/`          | The site-facing embed SDK for bring-your-own-subscription third-party web integration (TPWI M13). It runs **on the third party's own page**, which is what makes a reciprocal licence the wrong instrument for it.                                                                                                                                                            |
| `ah-lib/`                 | The standard library of agent prompts and skills.                                                                                                                                                                                                                                                                                                                             |

AGPL-3.0-only on the two TPWI packages would have defeated their purpose: §13
reaches a site that merely links them over a network, so the licence would have
taxed the third-party adoption the packages exist to enable. The platform code
that _generates_ artifacts into `js-libs/embed-protocol/src/generated/` stays
AGPL-3.0-only; only the emitted files are Apache-2.0, and each generator's own
header is therefore deliberately different from the header it writes.
