# Spec-vs-implementation audit: area ah-top-3 (partial)

Date: 2026-12-10. Base: `agents` @ `0abed1535a`.

**Status: PARTIAL.** The audit session for this area was stopped partway, during the host overload that morning, and was retired before it wrote this ledger. The audit manager reconstructed this page from the area's de-duplication claims and its four issue records. Treat any spec this area covers but this page doesn't list as **not audited**.

## Specs examined (from the filed records)

- `specs/Department-SaaS-Connectors.md`
- `specs/Encrypted-Chat-History-Database.md`

## Findings filed

| Spec location                              | Code location                                      | Issue                                                                                                                                                                                                                                               |
| ------------------------------------------ | -------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `specs/Department-SaaS-Connectors.md:183`  | `crates/ah-extensions/src/schema.rs:1179`          | [2026-12-10-the-saas-connectors-spec-example-manifest-is-refused-by-its-own-validation-rules.org](../../issues/2026-12-10-the-saas-connectors-spec-example-manifest-is-refused-by-its-own-validation-rules.org)                                     |
| `specs/Department-SaaS-Connectors.md:7104` | `crates/ah-rest-server/src/handlers/tasks.rs:1001` | [2026-12-10-the-saas-connectors-spec-names-the-retired-rest-extras-field-and-renamed-paths.org](../../issues/2026-12-10-the-saas-connectors-spec-names-the-retired-rest-extras-field-and-renamed-paths.org)                                         |
| `specs/Department-SaaS-Connectors.md:4705` | `crates/ah-extensions/src/schema.rs:1275`          | [2026-12-10-the-saas-connectors-spec-marks-unbuilt-amount-and-approval-scope-sections-with-the-built-checkmark.org](../../issues/2026-12-10-the-saas-connectors-spec-marks-unbuilt-amount-and-approval-scope-sections-with-the-built-checkmark.org) |
| `specs/Encrypted-Chat-History-Database.md` | `crates/ah-local-db`                               | a security record, held until its fix lands                                                                                                                                                                                                         |

The `Encrypted-Chat-History-Database.md` record is a security record. It is held until its fix lands, and it lands with the fix.

## Not checked

The rest of this area's specs were not reached. They should be re-audited in a later round.
