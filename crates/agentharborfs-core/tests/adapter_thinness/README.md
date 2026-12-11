# Adapter thinness: the measurement and its counting method

This test binary (`cargo test -p agentharborfs-core --test adapter_thinness`)
measures how thin the three AgentHarborFS platform adapters are, and holds the
number of places where an adapter discards or swallows a core result to the
baseline recorded in [`baseline.toml`](baseline.toml). It is milestone M1 of
`milestones/AgentHarborFS/Adapter-Thinning.milestones.org`; that file's
introduction says what an adapter may and may not own.

The measurement is a text analysis. No adapter is compiled or run, so the
Swift half of the FSKit adapter and the Windows-only WinFsp adapter are
measured on every host, from the sources they build from.

- `measure.rs` is the analyzer: a lexer for Rust, Swift and C, and the rules below.
- `main.rs` holds the tests: one fixture per rule, the regression check, the
  ratchet, and a planted-swallow control.
- `baseline.toml` is the recorded measurement.

## The tests

| Test                                                                                  | Fails when                                                                                                         |
| ------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| `adapter_swallow_count_does_not_regress`                                              | an adapter's swallow count is above `swallow_sites` in `baseline.toml`                                             |
| `adapter_swallow_baseline_is_current`                                                 | an adapter's swallow count is below it: lower the baseline in the change that removed the swallow                  |
| `every_adapter_part_is_found_and_measured`                                            | a measured directory is missing or empty, an adapter has no core calls, or the baseline omits an adapter           |
| `planted_swallow_is_caught_in_a_copy_of_the_adapter`                                  | a `let _ = af_close(..)` planted in a temporary copy of the FSKit Swift volume does not raise FSKit's count by one |
| the `rust_*`, `swift_*`, `c_*`, `comments_*`, `decision_*`, `core_methods_*` fixtures | a counting rule changed                                                                                            |

Each test writes its full output to `target/tmp/adapter-thinness/<test>.log`;
the regression test's log lists every swallow site with its file, line and
rule. Each run also writes the current measurement, in `baseline.toml`'s
format, to `target/tmp/adapter-thinness/current-baseline.toml`.

**Recording a new measurement.** Run the test binary and copy
`current-baseline.toml` over `baseline.toml`. Only `swallow_sites` is enforced,
per adapter and in both directions: the count may neither rise above the
baseline nor fall below it without the baseline falling too. A change that
removes one swallow and adds another in the same adapter keeps the count and
passes; the log's site listing is what shows the swap to a reviewer. The other
numbers are the record later milestones are scored against and drift
with every adapter change, so they are refreshed when a milestone records its
result, not on every commit.

**Measuring another tree.** `AH_ADAPTER_THINNESS_ROOT=<dir>` points the harness
at a tree with this repository's layout instead of the checkout (only the
adapter directories below and the `.rs` files under
`crates/agentharborfs-core/src` are read).
The planted-swallow control does this with a temporary copy.

## What is measured

| Adapter  | Part            | Directory (recursive)                                                      |
| -------- | --------------- | -------------------------------------------------------------------------- |
| `fuse`   | `fuse-host`     | `crates/agentharborfs-fuse-host/src`                                       |
| `winfsp` | `winfsp-host`   | `crates/agentharborfs-winfsp-host/src`                                     |
| `fskit`  | `extension`     | `adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension` |
| `fskit`  | `ffi`           | `crates/agentharborfs-ffi/src`                                             |
| `fskit`  | `fskit-bridge`  | `crates/agentharborfs-fskit-bridge/src`                                    |
| `fskit`  | `fskit-host`    | `crates/agentharborfs-fskit-host/src`                                      |
| `fskit`  | `fskit-sys`     | `crates/agentharborfs-fskit-sys/src`                                       |
| `fskit`  | `fskit-unified` | `crates/agentharborfs-fskit-unified/src`                                   |

Files are measured by extension: `.rs` as Rust, `.swift` as Swift, `.c` and
`.h` as C. A crate is measured from `src/` only, so its `tests/`, `benches/`
and `build.rs` are not adapter code. FSKit includes the FFI translation layer
(`agentharborfs-ffi`): only the FSKit adapter traverses it, the 2026-07-30
audit counted it with the adapter, and M0's swallows were split across it and
the Swift. Of FSKit's 17 swallow sites in today's baseline, 3 are in
`agentharborfs-ffi` (its `[adapters.fskit.parts.ffi]` entry in
`baseline.toml`). The ratchet holds FSKit's total, so a swallow removed from
the Swift can be traded for one added in the FFI layer; enforcing
`agentharborfs-ffi` as a separate row is a follow-up for M2.

## Counting method

**Lexing.** Each file is turned into tokens. Comments (`//`, `/* */`, nested
in Rust and Swift) are dropped; string and character literals become one
opaque token, so text inside a string — a log message naming `af_close`, or a
Swift `\(..)` interpolation — is never a call or a decision. Rust raw and byte
strings, Swift `"""` and `#".."#` strings and C preprocessor lines are
handled. Brackets are matched, and each token knows how many `(`/`[` and how
many `{` enclose it.

**Test code** (Rust) is removed before anything is counted: an item carrying
`#[test]`, `#[tokio::test]`, `#[cfg(test)]` or a `#[cfg(all(..))]` naming
`test` outside a `not(..)`, from the attribute to
the item's `;` or closing `}`; a whole file under `#![cfg(test)]`; and the
file of an out-of-line `#[cfg(test)] mod name;` (`name.rs` or `name/`). Swift
and C adapter sources contain no tests.

**`non_test_lines`** — physical lines (blank and comment lines included)
outside test code. This is the unit of the 2026-07-30 audit: its FUSE figure,
4948, is the line count of `adapter.rs` before its `#[cfg(test)]` module at
the audit's commit.

**`non_test_code_lines`** — of those, the lines holding code: not blank, not
comment-only. The better size measure where comments are long, as here.

**`core_call_sites`** — calls into the core:

- Rust: a call of an `FsCore` method on a receiver named `core` — `core.m(..)`,
  `self.core.m(..)`, `host.core.m(..)`, `self.adapter.core().m(..)`, with or
  without line breaks between the parts — where `m` is a method of
  an `impl FsCore` block in any `.rs` file under `crates/agentharborfs-core/src`,
  read from those files
  on every run; an associated call `FsCore::f(..)`; and a call of an `af_*` FFI
  entry point (not its `fn af_*` definition or `extern` declaration).
- Swift: a call of an `af_*` function (not its `func af_*` declaration).
- C: a call of an `af_*` function inside a function body (top-level
  declarations are not calls).

A call through an adapter's own wrapper method counts once, at the wrapper's
core call, not at each caller of the wrapper.

**`decision_sites`** — branches whose condition or pattern names a path
class, an error class, or an existence test:

- the branches: Rust `if`/`else if`/`if let`/`while` conditions, each arm
  pattern of a `match`, and `matches!(..)`; Swift `if`/`guard`/`while`
  conditions and `switch` `case` patterns; C `if`/`while` conditions and `case`
  labels;
- the names: error class — `FsError`, `ErrorKind`, `PermissionDenied`,
  `raw_os_error`, `errno`, `POSIXError`, `afResultToFSKitError`, the errno
  constants (`ENOENT`, `EEXIST`, `ENOTDIR`, ...), `STATUS_*` (NTSTATUS) and
  `ERROR_*` (Win32); existence — `is_file`, `is_dir`, `is_symlink`,
  `lower_layer_provides`, and any name containing `exist`, `whiteout`,
  `notfound` or `not_found`; path class — `starts_with`, `strip_prefix`,
  `ends_with`, `hasPrefix`, `hasSuffix`, `PathClass`, `BranchPath`, and any name
  containing `classif` or `category` (`PathCategory`, `classify_path_for_branch`).

A branch on `Ok`/`Err` alone is not a decision: it separates success from
failure without choosing between kinds of failure.

**`swallow_sites`** — core calls whose result is discarded or swallowed. Each
call counts once, under the first rule that matches it; the rule names below
are what the test's log shows.

| Rule                          | Language | Matches                                                                                                                                                                                                                                                                                                      |
| ----------------------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `rust.let-underscore`         | Rust     | `let _ = core..;`, `let _x = core..;`, `_ = core..;`, `let _ = (core..);`, `drop(core..)` — unless the call's result goes through `?`, `.unwrap()` or `.expect(..)`, or the call is an argument of another call                                                                                              |
| `rust.result-ok`              | Rust     | `.ok()` anywhere in the call's method chain before a `?`: the error becomes `None`                                                                                                                                                                                                                           |
| `rust.unwrap-or`              | Rust     | `.unwrap_or(..)`, `.unwrap_or_default()`, `.unwrap_or_else(..)` in the chain before a `?` — M3's `.unwrap_or(0)` on `resolve_path_in_branch_public`                                                                                                                                                          |
| `rust.if-let-ok-without-else` | Rust     | `if let Ok(..) = core.. { .. }` with no `else`                                                                                                                                                                                                                                                               |
| `rust.err-not-propagated`     | Rust     | `if let Err(e) = core.. { .. }`, or a `match core.. { .. }` arm `Err(_)`/`Err(e)`/`Err(ref e)` (or `_` beside an `Ok` arm), whose body does not hand the failure on (see below)                                                                                                                              |
| `rust.status-ignored`         | Rust     | a result tested in an `if` condition — `core..is_err()`, `!core..is_ok()`, `unsafe { af_x(..) } != 0` — whose failure branch does not hand the failure on                                                                                                                                                    |
| `rust.result-to-bool`         | Rust     | `.is_ok()`/`.is_err()` on a core result anywhere but an `if` condition (`let exists = core..is_ok();`): the error becomes a `bool`                                                                                                                                                                           |
| `rust.unused-result`          | Rust     | `af_x(..);`, `ffi::af_x(..);` or `unsafe { af_x(..) };` as a statement: an FFI status code nobody reads                                                                                                                                                                                                      |
| `swift.discard`               | Swift    | `_ = af_x(..)`, `let _ = ..af_x(..)..` (the call not nested in another call's arguments)                                                                                                                                                                                                                     |
| `swift.unused-result`         | Swift    | `af_x(..)` as a statement of its own — not a closure's single expression, nor the value of an `if`/`switch` expression, which are values; in a `defer`, `do`, `if`, `else`, loop or `switch` block it is a statement                                                                                         |
| `swift.failure-ignored`       | Swift    | `let rc = ..af_x(..)..` where no use of `rc` handles a failure: not a `guard`, not an `if rc != 0`/`rc < 0` body (or `if rc == 0` `else`) that hands it on, not any use outside a condition or a log call; and `if af_x(..) != 0 { .. }` (or `== 0` with an `else`) whose failure branch does not hand it on |
| `c.unused-result`             | C        | `af_x(..);` as a statement, `(void)af_x(..);`, `if (..) af_x(..);`                                                                                                                                                                                                                                           |
| `c.failure-ignored`           | C        | `if (af_x(..) != 0) { .. }` (or `< 0`, or `== 0` with an `else`) whose failure branch does not hand the failure on                                                                                                                                                                                           |

A failure is **handed on** when the branch body contains `return`, `throw`,
`Err`, `break`, `continue`, `panic!`/`unreachable!`/`bail!`/`todo!`/`unimplemented!`,
`fatalError`/`preconditionFailure`, `exit`/`abort`, Rust's `?` (in Swift and C
`?` is optional chaining or the conditional operator, not an exit), an error
reply (`reply.error(..)`), a `STATUS_*` or errno constant, or uses the bound
error or status (`e`, `rc`) other than in a logging call. The logging calls are
the macros `trace!`, `debug!`, `info!`, `warn!`, `error!`, `log!`, `println!`,
`eprintln!`, `print!`, `dbg!`; the functions `print`, `NSLog`, `os_log`, `dbg`,
`fprintf`, `printf`, `syslog`; and `x.level(..)` where the receiver's name
contains `log` (`logger.error(..)`, `Self.log.debug(..)`) and the level is
`trace`, `debug`, `info`, `notice`, `warning`, `warn`, `error`, `fault`,
`critical` or `log`. Logging alone does not hand a failure on: a
logged-and-ignored failure is a swallow.

When a status is tested in an `if` with no `else` and the failure is the path
that falls through (`if af_x(..) == 0 { return handle; }`), the site is handled
when the success body exits: the failure then reaches whatever follows the
`if`, which the rules do not judge further.

A swallow is not necessarily a defect — closing a handle on a path that is
already failing, or a capacity hint that is documented as best-effort, may be
deliberate — but each one is a place where the core's answer stops, and the
milestones after M1 remove them or justify them. The count is what the test
holds; the listing in the log is what a reviewer reads.

**Known limits.** The rules are syntactic. Not followed, so not counted:

- a Swift status assigned to a variable declared earlier (`let rc: Int32` then
  `rc = af_x(..)`), and a C status bound to a variable (`int rc = af_x(..);`
  then `if (rc) { log }`);
- a Rust core result bound to a name and dropped later, and a core call
  through a receiver alias (`let fs = &self.core;` then `fs.m(..)`);
- a bare `core.m(..);` statement in Rust, which the compiler's `must_use`
  lint already reports for a `Result`;
- an `af_x(..)` in a closure used as a statement (`handles.forEach { af_close($0) }`,
  a `withCString { af_x($0) }` whose value is dropped): a closure's single
  expression is taken as its return value;
- the fall-through after an `if` whose success body exits (above).

Counted although it may not be a swallow: a core method that returns an
`Option` (not a `Result`) and is `.unwrap_or`'d. The requirement is monotonicity, not
perfection: the same source always gives the same count, and a new discarded
result in any of the shapes above adds one.

## Validation against M0

M0's commit `e2f5a4283` ("stop the adapter swallowing core failures") removed
four identity-critical swallows and a `setXattr` that returned success for a
failed control request. Measured on its parent and on itself, FSKit's count
goes 18 -> 13, and the five sites that disappear are exactly those:
`createItem`'s and `createSymbolicLink`'s `_ = af_resolve_id(..)`,
`enumerateDirectory`'s logged-and-ignored `af_resolve_id`, `getRegisteredPid`'s
`af_register_process`, and `setXattr`'s `af_control_request`.

## Baselines

Today's measurement is `baseline.toml` (measured 2026-12-10 on
`a18af23364e3`, whose adapter and core sources are those of the milestone's
base `c8c26f326c95`):

| Adapter                   | non-test lines | code lines | core calls | decisions | swallows |
| ------------------------- | -------------: | ---------: | ---------: | --------: | -------: |
| FUSE                      |           5750 |       4463 |        119 |       174 |       24 |
| WinFsp                    |           8052 |       4654 |         82 |       102 |        7 |
| FSKit                     |           8327 |       6456 |        194 |       100 |       17 |
| — Swift/C extension       |           3095 |       2290 |         71 |        26 |       12 |
| — FFI and fskit-\* crates |           5232 |       4166 |        123 |        74 |        5 |

The 2026-07-30 audit's numbers, as it reported them (by a method it did not
record): FUSE 4948 LOC / 109 core-call sites / 11 decision sites; WinFsp ~2278
/ 40 / 109; FSKit 2680 Swift + 4665 FFI-and-bridge / 79. The same method as
today's, applied to the audit's tree (`2345789a73`, 2026-07-30, its paths then
named `agentfs`):

| Adapter                   | non-test lines | code lines | core calls | decisions | swallows |
| ------------------------- | -------------: | ---------: | ---------: | --------: | -------: |
| FUSE                      |           5288 |       4186 |        111 |       165 |       25 |
| WinFsp                    |           3036 |       2080 |         60 |        64 |        3 |
| FSKit                     |           7981 |       6254 |        185 |        96 |       14 |
| — Swift/C extension       |           3003 |       2254 |         69 |        26 |       11 |
| — FFI and fskit-\* crates |           4978 |       4000 |        116 |        70 |        3 |

The audit's FUSE LOC is `adapter.rs` alone; the table counts the whole crate's
`src/`. The decision counts differ most: the audit's definition of a decision
is not recorded, and this one is stated above so the count can be reproduced.

To measure an older commit, export its adapter and core sources under today's
directory names and point the harness at them:

```bash
c=2345789a73; dest=$(mktemp -d)
git ls-tree -r --name-only "$c" |
  grep -E '^crates/agent(harbor)?fs-(core|fuse-host|winfsp-host|ffi|fskit-[a-z]+)/src/|^adapters/macos/xcode/Agent(Harbor)?FSKitExtension/Agent(Harbor)?FSKitExtension/' |
  while read -r f; do
    n=$(printf '%s' "$f" | sed -E 's#^crates/agentfs-#crates/agentharborfs-#; s#AgentFSKitExtension#AgentHarborFSKitExtension#g')
    mkdir -p "$dest/$(dirname "$n")" && git show "$c:$f" > "$dest/$n"
  done
AH_ADAPTER_THINNESS_ROOT=$dest cargo test -p agentharborfs-core --test adapter_thinness adapter_swallow_count
```

The measurement is then `target/tmp/adapter-thinness/current-baseline.toml`.
