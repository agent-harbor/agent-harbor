# Threat audit tm-land-queue: the landing queue and who can get code onto `agents` (2026-12-10)

<!-- cspell:ignore neutralised authorisation -->

Session `tm-land-queue@audit-mgr`, code reading only.
Nothing was built, run, registered or probed.

## Tips

- agent-harbor `agents` read at **b7b7b366bb**
  (`b7b7b366bb17027af4ab266ee2831323710e42f4`). The brief named 56b0a9b1b7, an
  ancestor 5 commits behind. Re-checked unchanged before filing.
- Record store `agent-harbor/agent-harbor-manifests` `latest` at **2e128955**
  (`2e128955b5cba93ae714ead25379767adc7edeba`), read with `git show`.
- metacraft-dev-guidelines `latest` at **e6c65b4**
  (`policies/agents-landing-queue.md`).
- reprobuild-pm `latest` at **f42fda277**
  (`spec/Agents-Landing-Queue.md`, `spec/Agents-Push-Gate.md`).
- Every citation is `path:line@b7b7b366bb` unless it names another tip.

## Surfaces read

- `scripts/land_queue.py`: all of it. Covers registration, store compare-and-swap
  and sync, collection and R1–R3, merge, gate, hold, lease, notices, the App
  identity and the CLI.
- `scripts/test_land_queue.py`, for intent, in parts.
- `scripts/land-queue.service`, `scripts/land-queue@.service`.
- **Surface 4**: HELD, fix pending. <!-- 4b: neutralised -->
- `.pre-commit-config.yaml`: the pre-push hook entries.
- **Surface 6**: HELD, fix pending. <!-- 4b: neutralised -->
- `AGENTS.md` § "Landing on `agents`"; `specs/Agents-Branch-Gates.md`.
- Store: registrations under `landing/agent-harbor/branches/` (798 entries).
  There is no `landing/agent-harbor/config.toml`, so the queue runs in `direct`
  mode with no App.
- The fleet's `fleet-campaign` script, `cmd_send`: argument parsing only, for the
  notice route.
- "Push lock": `rg -l -i 'push.lock|push-lock' scripts` finds nothing at the tip.
  The policy rejected a push lock (design D, §9). The lock-like mechanisms that
  exist are the queue **lease** (`refs/landing/agent-harbor/lease` in the store)
  and the **hold** refs (`refs/landing/hold/*` on origin). Both were read.

## Model and spec sections checked

agent-harbor has no threat model for the landing queue: `docs/Security-Review-Threat-Model.md`
does not cover it. The expected behaviour was taken from:

- **Policy sections**: HELD, fix pending. <!-- 4b: neutralised -->
- **Shared-queue spec sections**: HELD, fix pending. <!-- 4b: neutralised -->
- the brief's actors: an agent session with the operator's credential, any fleet
  host user, a compromised landing hub, a branch author.

## Answers to the brief's questions

- **Brief question 1**: HELD, fix pending. <!-- 4b: neutralised -->
- **Brief question 2**: HELD, fix pending. <!-- 4b: neutralised -->
- **Brief question 3**: HELD, fix pending. <!-- 4b: neutralised -->
- **Who operates the hub, and what does it trust?**
  - The `ah` hub only verifies handles at registration and relays notices. A
    compromised hub can misreport `ah session show`, so it can accept or refuse
    registrations, and it can drop or alter notices. It cannot make anything
    land.
  - **Hub answer 2**: HELD, fix pending. <!-- 4b: neutralised -->
- **Is the push lock safe?**
  - A holder that dies is handled: heartbeat staleness, plus a same-host pid check.
  - **Lock answer 2**: HELD, fix pending. <!-- 4b: neutralised -->
  - **Lock answer 3**: HELD, fix pending. <!-- 4b: neutralised -->
- **Brief question 6**: HELD, fix pending. <!-- 4b: neutralised -->

## Findings (filed, confirmed)

Each was reported to audit-mgr on confirmation and claimed as `tm-land-queue`. A
second, independent reader re-read the cited code and agreed on each.

| #   | Finding         | Issue                                                                                                                                                  |
| --- | --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 1   | tracked as #491 | —                                                                                                                                                      |
| 2   | tracked as #492 | issues/2026-12-10-any-session-can-land-unreviewed-code-through-the-landing-queue-because-registration-is-unbound-to-a-reviewed-sha-security.org        |
| 3   | tracked as #493 | issues/2026-12-10-the-landing-queue-never-checks-that-its-checkout-runs-the-managed-pre-push-hook-so-a-missing-hook-lands-batches-ungated-security.org |

**Confirmer's severity notes**: HELD, fix pending. <!-- 4b: neutralised -->

## Deferred (ranked; not filed)

"Unconfirmed" means one reader only.

1. **Deferred item 1**: HELD, fix pending. <!-- 4b: neutralised -->
2. **Deferred item 2**: HELD, fix pending. <!-- 4b: neutralised -->
3. **Deferred item 3**: HELD, fix pending. <!-- 4b: neutralised -->
4. **Deferred item 4**: HELD, fix pending. <!-- 4b: neutralised -->
5. **Deferred item 5**: HELD, fix pending. <!-- 4b: neutralised -->
6. **Deferred item 6**: HELD, fix pending. <!-- 4b: neutralised -->
7. **Deferred item 7**: HELD, fix pending. <!-- 4b: neutralised -->

**Confirmer's further notes**: HELD, fix pending. <!-- 4b: neutralised -->

Refuted:

- **Option injection into `fleet-campaign` through a handle.**
  `fleet-campaign send` takes `<host> <window>` positionally
  (`fleet-campaign:1764-1788`, in the fleet's dotfiles), so a window name
  starting with `-` is not parsed as an option.

**Already recorded (evidence only)**: HELD, fix pending. <!-- 4b: neutralised -->

## Could not check

- **Could-not-check item 1**: HELD, fix pending. <!-- 4b: neutralised -->
- **Could-not-check item 2**: HELD, fix pending. <!-- 4b: neutralised -->
- **Could-not-check item 3**: HELD, fix pending. <!-- 4b: neutralised -->
- **Could-not-check item 4**: HELD, fix pending. <!-- 4b: neutralised -->
- The `ah` hub's server side of `session show` and `session prompt` (operation-id
  handling, authorisation of prompts).
