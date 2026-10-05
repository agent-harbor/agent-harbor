# Replacing a file the WinFsp adapter serves fails with "Incorrect function"

|             |                                                |
| ----------- | ---------------------------------------------- |
| Status      | open                                           |
| Recorded    | 2026-10-05                                     |
| Observed in | agent-harbor @ 838b6c5ef (`agents`)            |
| Area        | `crates/agentharborfs-winfsp-host/src/main.rs` |

## Observed

An open that replaces an existing file — `CreateFileW` with `CREATE_ALWAYS`,
`cmd`'s `>` redirection (and, inferred from the code below rather than
measured, `TRUNCATE_EXISTING`) — fails with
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
`STATUS_INVALID_DEVICE_REQUEST` for every `FILE_OVERWRITE`,
`FILE_OVERWRITE_IF` and `FILE_SUPERSEDE` open of an existing file.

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
