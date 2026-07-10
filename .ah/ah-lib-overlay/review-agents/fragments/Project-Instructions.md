# Agent Harbor Review Instructions

- Follow the repository-level instructions in `AGENTS.md`. In particular, do not run `just test-all` on the host.
- In Agent Harbor VM/devcontainer review sessions, the launcher already runs the
  agent inside the cached Nix devshell. Do not start a nested devshell for
  verification: do not run `nix develop`, `nix shell`, raw `cargo test`, raw
  `cargo check`, or raw `cargo nextest` to validate fixes. Use the repository's
  `just` targets so the configured Nix environment, logging, and timeouts are
  applied consistently. If a required `just` target is missing or broken, report
  that as an infrastructure issue instead of bypassing it.
- For workspace-wide Rust verification, use `just test-rust`. For narrow pure
  crate tests that do not spawn Agent Harbor helper binaries from `target/debug`,
  use `just test-rust-package-focused <crate> <test_name> [<test_name>...]`
  with the narrowest useful filters, for example
  `just test-rust-package-focused ah-cli reviewer_process_success_cleans_up_child_process_tree`.
  Use `just test-rust-package <crate> ...` when the selected tests may need the
  repository's prebuilt helper binaries. Reserve `just test-in-vm` for validating
  the VM isolation harness or reproducing VM-specific behavior.
  Avoid `-E` unless you have checked the quoting carefully: the `Justfile`
  injects extra recipe args into `bash -c`, so unquoted nextest expressions
  containing `test(...)` or `|` are parsed by the shell before nextest sees them.
- Avoid `just test-rust-single` unless no package-scoped invocation can exercise the target.
- Every security fix must include an automated regression test. New tests should write a unique log file and keep console output minimal on success.
- Keep commercial platform review work aware that `platform/` is a submodule and must be available in the review workspace before drawing conclusions about platform behavior.
