# New questions (confirm-ed030)

## N1 (from Q-954): Where does an add-on agent that lost its sequence floor get the host's minimum sequence?

The decision says the agent re-establishes its floor before it applies anything, and the drafted wording left the source as a choice: "[the producer's signed recovery response / the sink's applied-sequence record]". The spec (`spec/ReproOS-Add-On-Mode.md` §9.1, "The sequence floor", reprobuild-pm `4e453212`) now admits either source, so A19 cannot be built until one is chosen.

Options:

1. **The sink's record.** The sink already stores the sequence each tick reports (DET-AO-10 reads it). This needs a new authenticated read verb, because the sink's wire protocol has only two append verbs. A host bootstrapped without a sink cannot recover automatically.
2. **A producer-signed recovery response bound to the host.** This works without a sink. It needs a producer endpoint and a host nonce, so that a mirror cannot replay an old response.
3. **Both.** Use the sink where the host has one, and the producer otherwise.
4. **The operator.** No automatic source: `repro system addon` takes a floor the operator acknowledges.

Evidence: `spec/ReproOS-Add-On-Mode.md` §10.4 (the sink protocol "has only two append verbs"); threat model T2 and G58; `decisions/Q-954.md` (the drafted wording with the bracket).
