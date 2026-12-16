# AH CLI: Approvals (`ah approvals`)

[← Back to CLI Overview](README.md)

---

> **Status:** removed 2026-12-15. The operator had the decision-key code
> removed (relayed by the manager in Note 1455); the requirements it served,
> APR-AREQ12 to APR-AREQ15 in
> [Interactive-Login-Requests.md](../Interactive-Login-Requests.md), are
> retired.

`ah` has no `approvals` command. It had `ah approvals front-ends enrol`,
`list` and `revoke`, which managed the decision keys of front-ends that
decided approval requests themselves, and `ah approvals decide`, which
decided one request with such a key.

A local front-end app now decides approval requests as an approved app: the
person approves its connection once, and its Approve and Reject then take
effect directly
([Interactive-Login-Requests.md](../Interactive-Login-Requests.md)
APR-AREQ16 to APR-AREQ18). The person decides from Agent Harbor's own app or
WebUI, or from such an approved app.
