<!-- cspell:ignore RUNQUOTA Vaultwarden -->

# New questions raised while applying the ed029 decisions

Neither blocked an edit. Each decision was applied as written, and the open part is held in the
linked record. Both are in reprobuild-pm.

## N1 (from Q-638): may a host be admitted through the full engine's agent before A20 lands?

The operator chose to close D8 with a privilege split and a ramfs sink (milestone A20), and not
the recommendation, which also said "a high-stakes host is not admitted through it". Until A20
lands, a host run by the full engine's agent still keeps its secrets on disk and its decoders as
root. Nothing says whether such a host may be admitted at rollout stage 2 or 3 in the meantime.

- **Not before A20 for a high-stakes host**: Vaultwarden, a mainnet validator and the like wait for
  A20. Other hosts may be admitted.
- **Not before A20 for any host**: stages 2 and 3 refuse this entry point until A20 lands.
- **Admit as today**: §12.4 adds no condition. D8 stays an open deviation until A20.

Evidence: `spec/ReproOS-Add-On-Mode.md` §12.4, the D8 bullet ("Whether a host may be admitted ...
before A20 lands is the owner's decision"). `spec/ReproOS-Add-On-Mode-Threat-Model.md` D8 _Until
A20 lands_. Q-638's option 1 text. The record's § "Decision (2026-11-30)".

## N2 (from Q-670): does "never a host lease" cover a stale or unsupported parent?

The drafted rule says a supervising client under `RUNQUOTA_PARENT_LEASE` takes a sub-lease
"never a host lease". The protocol keeps two fallbacks to a host lease, and `b49dc27a` leaves both
in place:

- A variable naming a parent that is not live (`invalid argument`) falls back to a host lease.
  There is no reservation to wait behind, so this cannot deadlock.
- A daemon below `SubLeaseMinor` gets a host lease. This one can reproduce the hold-and-wait.

The options:

- **Keep both fallbacks**, as landed.
- **Keep the stale-variable fallback; refuse on an old daemon**: the client exits 1 and names the
  daemon upgrade.
- **Refuse in both cases.**

Evidence: `spec/RunQuota-Protocol-And-Client-Libraries.md` § Nested bridges (the first paragraph,
and the _Wire and admission_ bullets on `SubLeaseMinor` and `invalid argument`). Q-670's drafted
wording.
