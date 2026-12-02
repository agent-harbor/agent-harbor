<!-- cspell:ignore gset -->

# New questions (confirm-re055)

Questions that no entry of `questions/index.tsv` covers yet, raised while reconciling findings. Each one is referenced from
`resolutions.json` as `new:<n>`.

## new:1 Does the gosti-serve liveness probe sit outside the work-handler pool?

- Project: metacraft-pm (devops-modules `docs/gosti-serve.md`, gosti-serve NixOS and darwin modules). Cluster
  vm-harness-and-multi-os-automation, finding "healthy overload triggers destructive restarts" (nmx-b1 #7).
- Record: metacraft-pm `issues/2026-11-29-the-gosti-serve-watchdog-counts-a-saturated-handler-pool-as-a-failure-so-a-busy-daemon-is-restarted.md`,
  now `open`, confirmed by an expected-failure VM test (devops-modules `agents` `6fc5901`).

**Question.** The document promises "a busy daemon is never restarted", but the watchdog counts a 503 from a saturated handler
pool as a failed probe and restarts the daemon, killing creates that can run for 12 h. How should a probe tell "busy" from
"dead"?

**Options.**

1. Answer the liveness probe outside the work-handler pool (or from a reserved handler). Saturation becomes a readiness or
   admission signal with its own alert, and only an unanswered probe (timeout or refused connection) counts toward a restart.
   This is the record's proposal.
2. Keep one probe, but do not count a 503 (or a named "busy" answer) toward the restart threshold. Smaller change, but a daemon
   wedged in a state that still answers 503 is never restarted.
3. Withdraw the promise: the document says a saturated daemon may be restarted, and states the cost to in-flight creates.

**Report (nmx-b1, `reports/nmx-b1/report.md`).**

> 7. **Holds** (medium). The doc promises "a busy daemon is never restarted" and counts a 503 as a failure; the module
>    implements the latter. The darwin module admits a restart kills legitimate creates, and creates carry a 12 h timeout.
>
> **Record 3** and **record 7**: the expected behaviour is "Not specified. Proposed:" in each record. An exclusive-lease rule,
> and liveness probes answered outside the handler pool, are design choices for the owner.

## new:2 Must a gset attach name the action it belongs to?

- Project: reprobuild-pm (nim-shm-gset). Cluster nim-shm-shared-memory-libraries, finding "a recycled path does not bind a
  producer to its intended action" (nsg-b1 F1).
- Record: reprobuild-pm `issues/2026-11-29-a-gset-producer-that-attaches-after-a-reset-is-bound-to-whichever-action-the-chain-now-serves.md`,
  status "confirmed (the expectation is proposed; the fix starts with the owner accepting it)".

**Question.** After a reset, a producer that attaches by path joins whichever action the chain now serves, because
`attachSetT` checks only the seal and the boot. Should an attach carry the expected action identity and be refused when it
does not match?

**Options.**

1. Yes (the record's proposal): the path handed to a monitored tree carries, or comes with, the chain's identity for that
   action (run identity or expected generation), and `attachSetT` refuses after registering, inside the seal handshake, when
   it differs. How the identity crosses `fork`/`exec` goes into `In-Process-Monitor-Hosting.md`.
2. No: state in the README that a path names a chain, not an action, and that a host must not recycle a chain while
   descendants of an earlier action may still attach.
3. Park it while `reset`/`SetPool` have no consumer (io-mon creates a fresh chain per action), and reopen it with the first
   consumer.

**Report (nsg-b1, `reports/nsg-b1/report.md`).**

> **F1, holds (Low):** a gset producer that attaches after a reset is bound to whichever action the chain now serves.
> `attachSetT` checks only the seal and the boot, and never an expected action identity.
>
> Severity: ... The main reason is that gset `reset`/`SetPool` "have **no consumer**" (`spec/In-Process-Monitor-Hosting.md`
> CORRECTION 2)

## new:3 Must a gset registry entry's identity be unable to recur under pid reuse?

- Project: reprobuild-pm (nim-shm-gset). Cluster nim-shm-shared-memory-libraries, finding "pid only registry reclamation has
  an unspecified aba hazard" (nsg-b1 F3).
- Record: reprobuild-pm `issues/2026-11-29-a-gset-registry-scanner-that-pauses-can-clear-a-live-producer-whose-pid-reused-a-dead-one.md`,
  status "confirmed (the expectation is proposed; the fix starts with the owner accepting it)".

**Question.** The producer registry clears dead entries by a CAS on the bare pid, so a scanner that pauses can clear a live
producer that reused a dead one's pid, while the README says pid reuse "can only … cause a spurious refusal". Should the entry
hold an identity that a reused pid cannot reproduce?

**Options.**

1. Yes (the record's proposal): the entry holds the pid with the process start time, or a per-attach incarnation counter in
   the same word; both the dead-entry clear and `unregisterProducer` compare the whole value, and the README states what the
   registry guarantees under reuse.
2. No: keep the bare pid, correct the README to state the ABA window, and restrict attacher-side reclamation (for example, to
   reset's sealed scan only, which the report found harmless).
3. Park it with new:2 while `reset` has no consumer.

**Report (nsg-b1, `reports/nsg-b1/report.md`).**

> **F3, holds in part (Low):** a CAS on the bare pid lets a paused attacher-side `reclaimDeadProducers` clear a live producer
> that reused the pid. The README states the opposite ("pid REUSE can only … cause a spurious refusal"). Reset's own scan runs
> under the seal and is harmless.
