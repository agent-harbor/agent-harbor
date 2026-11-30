# New questions (confirm-ed031)

## N1 (from Q-968): How does the operator acknowledge the new plan id when the remote Anywhere apply stops after bootstrap?

The decision says step 5 of `repro anywhere --mode addon` recomputes the §7.1 plan after bootstrap and, when its plan id differs from the projected one, stops, prints both, and applies only after the operator acknowledges the new plan id. By then bootstrap has run and step 8 removes the command's tmpfs with the profile text, so the spec (`spec/ReproOS-Add-On-Mode.md` §6.5.3 step 4, reprobuild-pm `17e3e32a`) does not say how that acknowledgement is given or what exit code the stop has.

Options:

1. **Re-run with a plan-id flag.** A re-run of the same command with `--expect-plan <digest> --expect-addon-plan <id>` finds the host already bootstrapped by this plan, skips bootstrap, and applies only under that plan id. The command needs to recognise its own completed bootstrap.
2. **Hand over to `repro infra apply`.** The stop exits with its own code, keeps the profile text on the host (or writes it with `--applied-profile-out`), and prints a `repro infra apply --plan <id>` command for the operator to run. This needs no new flag, but leaves the one-command flow.
3. **Interactive confirmation.** The command asks on its terminal and applies on a yes. This does not work in batch use, and the spec's flow is non-interactive.

Evidence: `decisions/Q-968.md`; `spec/CLI/anywhere.md` § "Exit Codes" (only 0, 1, 2 and 3 exist); §6.5.3 steps 5 and 8.
