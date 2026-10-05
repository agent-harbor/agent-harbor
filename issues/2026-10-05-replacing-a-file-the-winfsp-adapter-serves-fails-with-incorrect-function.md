# Replacing a file the WinFsp adapter serves fails with "Incorrect function"

|             |                                                |
| ----------- | ---------------------------------------------- |
| Status      | in-progress (agent-harbor `agents`)            |
| Recorded    | 2026-10-05                                     |
| Observed in | agent-harbor @ 838b6c5ef (`agents`)            |
| Area        | `crates/agentharborfs-winfsp-host/src/main.rs` |

## Observed

An open that replaces an existing file — `CreateFileW` with `CREATE_ALWAYS`,
`cmd`'s `>` redirection and `NtCreateFile(FILE_SUPERSEDE)` — fails with
`ERROR_INVALID_FUNCTION` (1) on a file the WinFsp volume serves. In a
`--mount-rw` carve-out holding `one.txt`, inside the sandbox, on the
interpose transport (§ 5.8 map on) and the WinFsp transport alike:

```
drive_alias_probe write W <carve>\one.txt PROBE   ->  W=ERR:1
cmd.exe /c "echo CMD> <carve>\one.txt"            ->  Incorrect function.   (exit 1)
```

The file is unchanged. Creating a new file there works, and so does bash's
`echo NEW > <carve>\one.txt` (MSYS2 opens without a replacing disposition and
truncates afterwards).

The adapter implements no `Overwrite` callback, so WinFsp answers
`STATUS_INVALID_DEVICE_REQUEST` for an overwriting open of an existing file
that reaches it. `CreateFileW(TRUNCATE_EXISTING)` was measured to work (table
below); the `CREATE_ALWAYS` and `FILE_SUPERSEDE` opens fail.

### Measured on 9f1dbaff9, by path class

`e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host` (probe
`drive_alias_probe replace`), interpose (§ 5.8 map on) and WinFsp transports
alike, each fixture file holding 38 bytes, compared with the same operation
on an identical host directory:

| Operation                                    | Host                                    | Carve-out (`--mount-rw`, adapter)              | Read-only directory (adapter) | Workspace (shim, forwarded handle)  |
| -------------------------------------------- | --------------------------------------- | ---------------------------------------------- | ----------------------------- | ----------------------------------- |
| `CREATE_ALWAYS` (`FILE_OVERWRITE_IF`)        | OK, `183`                               | `ERR:1` (`ERROR_INVALID_FUNCTION`)             | `ERR:5`                       | OK, last error `0`                  |
| `TRUNCATE_EXISTING` (`FILE_OVERWRITE`)       | OK                                      | OK — **not** affected                          | `ERR:5`                       | OK                                  |
| `NtCreateFile(FILE_SUPERSEDE)`               | OK, `Information=0` (`FILE_SUPERSEDED`) | `0xc0000010` (`STATUS_INVALID_DEVICE_REQUEST`) | `0xc0000022`                  | OK, `Information=1` (`FILE_OPENED`) |
| `CREATE_ALWAYS`, hidden file, `NORMAL` asked | `ERR:5`                                 | `ERR:1`                                        | `ERR:5`                       | OK — the file is replaced           |
| `CREATE_ALWAYS`, hidden file, `HIDDEN` asked | OK, `183`                               | `ERR:1`                                        | `ERR:5`                       | OK, last error `0`                  |
| `cmd /c "echo CMD> f"`                       | exit 0, `CMD`                           | exit 1, "Incorrect function."                  | exit 1                        | exit 0, `CMD`                       |

Every failed carve-out replacement left the file unchanged; the read-only
directory denied every replacement and its files were untouched. The
workspace is not served by the adapter (its objects are forwarded handles on
the backstore), so its differences are not this defect: they are recorded in
`2026-10-05-replacing-a-workspace-file-reports-a-new-file.md` and
`2026-10-05-sandboxed-files-report-synthetic-attributes.md`.

## Expected

`specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md` lists
`Overwrite(FileSystem, FileContext, FileAttributes, ReplaceFileAttributes,
AllocationSize, FileInfo)` among the callbacks the adapter implements, and
`Local-Sandboxing-on-Windows.md` § 5.2 row 4 makes a carve-out "direct host
R/W". For a read-only passthrough object the open must keep failing, with
the error a write there gets (`ERROR_ACCESS_DENIED`).

## Evidence

Manual run on 838b6c5ef: `ah sandbox --fs-snapshots
agentharborfs-interpose|agentharborfs-winfsp --mount-rw <carve> -- bash -c
"drive_alias_probe write W '<carve>\one.txt' PROBE; cmd.exe /c 'echo CMD> <carve>\one.txt'"`.
Found by an earlier revision of
`e2e_windows_sandbox_file_identity_is_the_objects`, which rewrote a carve-out
file (`W_CARVE=Some("ERR:1")`).

## Related

- WinFsp `FSP_FILE_SYSTEM_INTERFACE::Overwrite`:
  <https://winfsp.dev/apiref/struct_f_s_p___f_i_l_e___s_y_s_t_e_m___i_n_t_e_r_f_a_c_e/>.
