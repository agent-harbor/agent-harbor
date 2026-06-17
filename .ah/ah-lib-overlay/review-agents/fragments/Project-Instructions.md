# Agent Harbor Review Instructions

- Follow the repository-level instructions in `AGENTS.md`. In particular, do not run `just test-all` on the host.
- For workspace-wide Rust verification, use `just test-in-vm`. For a single safe package, prefer `just test-rust-package <crate> -E 'test(<name>)'` with the narrowest useful filter.
- Avoid `just test-rust-single` unless no package-scoped invocation can exercise the target.
- Every security fix must include an automated regression test. New tests should write a unique log file and keep console output minimal on success.
- Keep commercial platform review work aware that `platform/` is a submodule and must be available in the review workspace before drawing conclusions about platform behavior.
