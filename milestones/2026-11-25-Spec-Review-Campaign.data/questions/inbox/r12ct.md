<!-- cspell:ignore CTFS RDLCK SETLEASE WRLCK ctfs filemap -->

# Questions for the operator, batch r12ct (codetracer-pm, private)

> Manager-only. Each quotes the private codetracer-pm specifications at `latest` `7da0e6a9`.

## Q1. Is a read-only or private mapping of a regular file that another process writes refused, or recorded as the bytes at finalize?

**Question.** When the recorded program maps a regular file read-only or `MAP_PRIVATE`, and another process writes that file during the recording, should the recording detect it (and refuse by name), or keep today's rule that the file is pinned by a finalize-time hash plus an at-mapping `fstat` stamp?

**Finding.** r12ct s2-9 (held in part, medium). `MCR-Linux-Instruction0.md` §3.8, "What the recording carries":

> `filemap.bin` pins a file by hashing it at FINALIZE, so the in-process recorder also stamps every file-backed `mmap` with the mapped file's identity AT THE MAPPING (an `fstat` in the recorder: dev, inode, size, mtime, ctime —

and §3.7, "A memory-filesystem file another process writes, measured 2026-11-26":

> Finalize's identity check does not see the server's stores: on tmpfs a store moves the file's mtime and ctime only when it write-faults a page

Another-writer detection exists only for writable `MAP_SHARED` mappings (XW-3: a write lease, `F_SETLEASE F_WRLCK`, plus an `IN_OPEN` watch) and memory-filesystem files (XO-3). A disk file mapped read-only or private while another process writes it through an already-dirty shared page, or within one timestamp tick, records bytes the program never read. (The finder's "restore the bytes and timestamps" trigger does not hold: userspace cannot restore ctime.)

**Options.**

1. **Take a read lease at the mapping** (`F_SETLEASE F_RDLCK`, which the kernel grants only when no writable open exists), and keep an `IN_OPEN`/`IN_MODIFY` watch until finalize. A writable open by another process is a refusal by name. Consequence: every recording that maps a file another process has open for writing (log files, databases, shader caches) is refused; costs one `fcntl` and one watch per mapped file. Linux grants a lease only to the file's owner or a holder of `CAP_LEASE`, so the lease cannot be taken on files the recording user does not own (system libraries owned by root). Those files need a different rule: one the user cannot write and no other process holds writable, checked by the same `IN_OPEN` watch, or a stated residual for root's own writes.
2. **Copy the mapped bytes at the mapping** for every file another process holds open for writing (detected with the same lease probe), as `--portable` already does for memory-filesystem files. Consequence: correct recordings in more cases, at the cost of the copy.
3. **Keep the finalize-time rule** and state the residual by name in §3.8. Consequence: silently wrong recordings stay possible for this class.

**Recommendation.** Option 1, with option 2 as the later remedy for a class the refusal meets in practice. It extends XW-3's mechanism and fails closed.

**Drafted wording (§3.8, after the identity stamp):**

> A file another process may write is not pinned by its identity alone. At every file-backed mapping of a file the recording user owns, the recorder takes a read lease on the file (`F_SETLEASE F_RDLCK`), which the kernel grants only when no other process holds it open for writing, and watches it until finalize. A refused lease, or a later writable open by another process (the lease break), refuses the recording by name, naming the file and the mapping. A file the user does not own is watched for writable opens (`IN_OPEN`) from the mapping to finalize, with the same refusal.
>
> (Whether `IN_OPEN` sees the open mode is to be checked before this text is adopted; if it does not, the non-owned case is a stated residual.)

## Q2. Does quiescence end a file-only follower's follow mode, or only make it a quiet progress view?

**Question.** A follower that cannot attach to the live coordination page treats "the file's length and root region unchanged over an interval" as closure and stops polling. Should quiescence instead mark the source _quiet_, keep polling (at a lower rate), and reserve "finalized" for an authoritative close?

**Finding.** r12ct ctfs-2 (held in part, medium). `Seek-Based-CTFS-Reader.md` §5.6.2, "Finalization signal":

> else goes by quiescence, the file's length and root region unchanged over an interval the source states.

§5.6.4: "and stops polling once `source.is_finalized()` is true." The rule comes from the public normative `codetracer-trace-format-spec` `ctfs-container.md` §6 ("Otherwise it goes by quiescence ..."). A recorder paused at a breakpoint longer than the interval ends the follower's view for good; the "re-validate after close" that §6 asks of a progress view then never happens. (The overlay half of the finding is mostly answered: an appender takes the live page exclusively. The db-backend's `FollowFileSource` still uses `meta.dat`, which CKF-6a already plans.)

**Options.**

1. **Quiet is not closed.** `BlockSource` reports `quiet` (no growth over the interval) separately from `finalized` (page `closed`, a server's or the tool's report, or a caller that knows the file is finished). Follow mode slows down when quiet and stops only when finalized; the overlay accepts only finalized. Consequence: the public `ctfs-container.md` §6 sentence changes too; a follower of a recording whose writer died without closing polls until the user closes it.
2. **Keep quiescence as closure** and state that a writer paused longer than the interval ends a file-only follower's view. Consequence: no format change; silent truncation of live views stays possible.

**Recommendation.** Option 1.

**Drafted wording (Seek §5.6.2, replacing the quiescence clause):**

> A source that cannot attach and has no such report never infers closure. When the file's length and root region stay unchanged over an interval the source states, it reports itself `quiet`: follow mode polls it less often and keeps every result provisional, and a quiet source is not finalized.

and in `ctfs-container.md` §6 "Reading": "Otherwise it is a progress view for as long as it reads: quiescence makes it poll less often, never treat the container as closed."

## Q3. Does the seek-based reader promise a call tree for a live or killed recording?

**Question.** `calls.dat` is in call-entry order and each record completes when its call returns, so its first chunk seals only at close in practice. Should the reader design state that a live or killed recording has no call context, or should the format gain separately published entry and completion records?

**Finding.** r12ct ctfs-7 (held in part, medium). `Seek-Based-CTFS-Reader.md` §1.3 item 4: "enabling concurrent readers during recording (e.g., live-tail of an ongoing trace)"; §6.3: "A call record is complete when it is written: `calls.dat` is in call-entry order and each record is finalized when its call returns". The public `ctfs-container.md` §6, "Durability", rule 4, accepts the limit: "its first chunk seals only once its ... returned -- in practice, at close, since the root call is among them. A crashed container ..." usually carries no call records. The reader design advertises live tail and derives call context, stack and step-over depth from `calls.dat` (§2.2) without carrying that limit forward.

**Options.**

1. **State the limit in the reader design.** While no sealed `calls.dat` chunk covers a step, the reader reports its call context as unavailable, by name, and the call trace, call stack and step-over depth say so; a killed recording is read the same way. Consequence: no format change; live views have no call tree.
2. **Publish entry records at call entry and completion records keyed by `CallKey` at return** (a format change in `trace-events.md` and `internal-files.md`), with the reader's call states `open`, `returned`, `unwound` and `truncated`. Consequence: live and killed recordings keep their call tree; every writer and reader changes.

**Recommendation.** Option 1 now, because it describes the accepted format. Option 2 is a format decision the owner may take separately.

**Drafted wording (Seek §6.3, after the quoted bullet):**

> So a call's record is readable only once the `calls.dat` chunk that holds it seals, which for a chunk holding the root call is at close. Until then, and in a recording killed before close, a step whose call is not in a sealed chunk has no call context: the reader returns that it is unavailable, and the call trace, call stack, function name and step-over depth say so, never a guessed call.
