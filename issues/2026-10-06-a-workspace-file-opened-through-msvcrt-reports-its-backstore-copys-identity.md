# A workspace file opened through msvcrt.dll's `_open` / `_wopen` reports its backstore copy's identity

|             |                                                                                 |
| ----------- | ------------------------------------------------------------------------------- |
| Status      | open                                                                            |
| Recorded    | 2026-10-06                                                                      |
| Observed in | agent-harbor @ ec3e088bb (`agents`)                                             |
| Area        | `agentharborfs-interpose-shim` (`windows/hooks.rs`, `crt_fd_open_via_daemon()`) |

## Observed

One unmodified workspace file, `one.txt`, opened four ways in one sandboxed
process; the identity each handle reports (`GetFileInformationByHandle`,
`dwVolumeSerialNumber:index`):

| Open                   | Interpose (map on)              | WinFsp                          |
| ---------------------- | ------------------------------- | ------------------------------- |
| `CreateFileW`          | `8e1fb368:6000000002b8a306`     | `8e1fb368:6000000002b8a3ec`     |
| msvcrt.dll `_wopen`    | **`8e1fb368:6000000004b8a358`** | **`8e1fb368:6000000004b8a445`** |
| msvcrt.dll `_wsopen_s` | `8e1fb368:6000000002b8a306`     | `8e1fb368:6000000002b8a3ec`     |
| UCRT `_wopen`          | `8e1fb368:6000000002b8a306`     | `8e1fb368:6000000002b8a3ec`     |

Each run used its own fresh workspace; the `CreateFileW` row is that
workspace's host file (measured on the host after the run:
`HOST_INFO=8e1fb368:6000000002b8a306` and `…6000000002b8a3ec`). On the host
all four opens report the host file. The msvcrt `_wopen` handle reports
another object — the file's copy in the session backstore — in
`GetFileInformationByHandle` and in `FileIdInfo`
(`0000000000b8a3580000000000000004`, the copy's own ReFS id), so a program
comparing identities (MSYS2/Cygwin's `st_ino`, Rust's `same-file`, git's
index stat data) sees two files where there is one. Both transports, because
on both a workspace open goes through the shim.

## Expected

`Local-Sandboxing-on-Windows.md` § 5.8 "File identity": a workspace object
"reports the identity the overlay gives it — `FsCore::object_identity_in_branch`
— not the copy's own", and the shim "writes it into every reply on the handle
that carries a file identity". An unmodified workspace file reports its host
file's index whatever API opened it. § 1.2: the APIs that report on an
operation "answer as they would there" — outside the sandbox the four opens
above name one file.

## Evidence

A ~250-line C probe (MinGW-w64 UCRT gcc 16.1; it imports one msvcrt.dll
symbol through a `dlltool` import library so msvcrt.dll is loaded before the
shim initializes, as in a MinGW program built against msvcrt), run on the
host and with `ah sandbox --fs-snapshots agentharborfs-interpose`
(`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and `--fs-snapshots agentharborfs-winfsp`
under `cmd.exe /c`, on a fresh git workspace on `D:` (a ReFS Dev Drive),
every binary built from ec3e088bb. `probe crt C <ws>\one.txt` opens the file
with `CreateFileW`, then msvcrt.dll's `_wopen(path, _O_RDONLY|_O_BINARY)`
and `_wsopen_s` (`GetProcAddress`), then the UCRT's `_wopen`, and prints the
identity of each handle (`_get_osfhandle` of the descriptor). Interpose run:

```
C_WIN32_INFO=8e1fb368:6000000002b8a306
C_MSVCRT_LOADED_AT_START=yes
C_MSVCRT_WOPEN_INFO=8e1fb368:6000000004b8a358
C_MSVCRT_WOPEN_ID128=108e1fd68e1fb368:0000000000b8a3580000000000000004
C_MSVCRT_WSOPEN_S_INFO=8e1fb368:6000000002b8a306
C_UCRT_WOPEN_INFO=8e1fb368:6000000002b8a306
```

Cause (from the code): `crt_fd_open_via_daemon()` — the msvcrt `_open` /
`_wopen` hooks' daemon path — registers the forwarded handle
(`HandleMap::register`) and honours inheritance, but never calls
`HandleMap::record_open_reply` with the daemon's `FdOpenWindowsResponse::file_index`
(and `reparse_tag`), which `fd_open_via_daemon()` — the `CreateFile*` /
`NtCreateFile` path — does. `super::file_identity` then has no identity to
write for the handle and the kernel's answer, the backstore copy's, goes out.
The same handle passed to another process is announced with that missing
identity (`passed_handles::passed_handle_for` reads `entry.file_index`).

Only msvcrt.dll's `_open` / `_wopen` are hooked (`attach_msvcrt_hooks`); the
UCRT's open and msvcrt's other opens (`_wsopen_s`) reach `CreateFileW` and its
hook, which records the identity.

## Confirmed on 63da55eba, every CRT open entry (2026-10-07)

`drive_alias_probe crt` (the in-tree probe of
`e2e_windows_sandbox_a_crt_open_is_the_open_it_makes_on_the_host`; msvcrt.dll
a static import, so loaded before the shim initializes) opens a workspace's
`one.txt`, directory `sub`, a name under a missing directory and new files
through msvcrt.dll's and the UCRT's `_open`, `_wopen`, `_sopen`, `_wsopen`,
`_sopen_s`, `_wsopen_s`, `fopen` and `_wfopen`, and compares each answer with
the host's from an identical directory. On `agents` at 63da55eba, interpose
(map on) and WinFsp alike, 32 violations per transport:

| Open                                                                      | Host                                    | Sandbox                                      |
| ------------------------------------------------------------------------- | --------------------------------------- | -------------------------------------------- |
| msvcrt `_open` / `_wopen` of `one.txt`: handle identity                   | `8e1fb368:6000000002b98ea8` (host file) | `8e1fb368:6000000002b98eae` (backstore copy) |
| msvcrt `_open` / `_wopen`, `_O_CREAT` on `one.txt`: last error            | 183                                     | 0                                            |
| msvcrt `_open` / `_wopen`, `_O_CREAT \| _O_EXCL` on `one.txt`             | `errno=17,doserrno=80,lasterr=80`       | `errno=17,doserrno=0,lasterr=0`              |
| msvcrt `_open` / `_wopen` of `missing\none.txt`                           | `errno=2,doserrno=3,lasterr=3`          | `errno=65538,doserrno=0,lasterr=0`           |
| msvcrt `_open` / `_wopen`, new file, `pmode` `_S_IREAD`: attributes after | `0x21`                                  | `0x20`                                       |
| msvcrt `_open` / `_wopen`, new file, `_O_TEMPORARY`: after the close      | gone (`ERR:2`)                          | `0x20` (kept)                                |
| msvcrt `_open` / `_wopen`, new file, `_O_SHORT_LIVED`: attributes after   | `0x120`                                 | `0x20`                                       |
| all 16 entries (both runtimes) of the directory `sub`                     | `errno=13,doserrno=5,lasterr=5`         | `OK`                                         |
| `CreateFileW` of `sub` without `FILE_FLAG_BACKUP_SEMANTICS`               | `ERR:5`                                 | `OK`                                         |
| `NtOpenFile(FILE_NON_DIRECTORY_FILE)` of `sub`                            | `ERR:0xc00000ba`                        | `OK`                                         |

Only msvcrt.dll's `_open` / `_wopen` are hooked (`attach_msvcrt_hooks`); their
route (`crt_fd_open_via_daemon`) sends a plain `Request::fd_open` and records
neither the reply's identity nor anything the CRT asks of `CreateFileW` — the
read-only attribute of a `pmode` without `_S_IWRITE`, `_O_TEMPORARY`'s
delete-on-close (which 63da55eba made the `CreateFile*` / `NtCreateFile`
paths honour), `_O_SHORT_LIVED`'s `FILE_ATTRIBUTE_TEMPORARY` — and it sets
`errno` to the daemon's errno, wire-only `PATH_NOT_FOUND_ERRNO` included,
without `_doserrno` or the last-error value. The other twelve entries reach
`CreateFileW` and match the host, inheritability (`_O_NOINHERIT`, `N`)
included, but for the directory row: the `CreateFileW` / `NtCreateFile` hooks
let a directory be opened by an open that asked for a non-directory, because
the daemon opens a directory with backup semantics whatever the caller asked.

## Suggested direction

Call `record_open_reply(handle, resp.reparse_tag, resp.file_index)` in
`crt_fd_open_via_daemon()` as `fd_open_via_daemon()` does — better, have both
paths share one "register a forwarded open" helper so the next field added to
the open reply cannot be recorded on one path only.

## Related

- `e2e_windows_sandbox_file_identity_is_the_objects` pins the identity of the
  `CreateFileW` path only.
- aab70be62 (workspace handles report the overlay's identity), 435b25d27
  (passed handles), which noted this path.
