# AH CLI: Approvals (`ah approvals`)

[← Back to CLI Overview](README.md)

---

> **Status:** to be removed (decided 2026-12-15). The operator had the
> decision-key code removed (relayed by the manager in Note 1455); the
> requirements it served, APR-AREQ12 to APR-AREQ15 in
> [Interactive-Login-Requests.md](../Interactive-Login-Requests.md), are
> retired.

`ah approvals` is to be removed with the rest of the decision-key code. Its
commands, `ah approvals front-ends enrol`, `list` and `revoke`, which manage
the decision keys of front-ends that decide approval requests themselves,
and `ah approvals decide`, which decides one request with such a key, are
deprecated until then, and this page no longer specifies them.

A local front-end app decides approval requests as an approved app instead:
the person approves its connection once, and its Approve and Reject then
take effect directly
([Interactive-Login-Requests.md](../Interactive-Login-Requests.md)
APR-AREQ16 to APR-AREQ21). The person decides from Agent Harbor's own app or
WebUI, or from such an approved app.
