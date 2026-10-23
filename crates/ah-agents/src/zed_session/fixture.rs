// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Synthetic Zed stores for tests: a `threads.db` with zstd-compressed and
//! plain rows, an LMDB `data.mdb` written page by page in LMDB's own layout
//! (see [`super::lmdb`]), and text threads. Every thread is made up; only
//! the shapes are Zed's (see [`super::render`]).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The id of the current-format thread of [`write_threads_db`].
pub const THREAD_ID: &str = "0c0ffee0-0000-4000-8000-00000000z001";
/// The id of the plain-JSON legacy thread of [`write_threads_db`].
pub const LEGACY_THREAD_ID: &str = "0c0ffee0-0000-4000-8000-00000000z002";
/// The id of the empty thread of [`write_threads_db`].
pub const EMPTY_THREAD_ID: &str = "0c0ffee0-0000-4000-8000-00000000z003";
/// The ids of the LMDB threads of [`write_lmdb_store`]: the second is also
/// in [`write_threads_db`]'s store (migrated), under its legacy id.
pub const LMDB_THREAD_IDS: [&str; 2] = ["0c0ffee0-0000-4000-8000-00000000l001", LEGACY_THREAD_ID];
/// The id of [`write_text_thread`]'s text thread.
pub const TEXT_THREAD_ID: &str = "0c0ffee0-0000-4000-8000-00000000t001";
/// The workspace folder the threads were created against.
pub const WORKSPACE: &str = "/synthetic/zed-workspace";

/// A `DbThread` ("0.3.0") with every message and content variant Zed writes,
/// one message variant and one content variant it does not, and a tool
/// result whose tool use is in no message.
pub fn db_thread() -> Value {
    json!({
        "version": "0.3.0",
        "title": "Synthetic Zed thread",
        "updated_at": "2026-01-02T03:04:05Z",
        "model": {"provider": "synthetic-provider", "model": "synthetic-model"},
        "profile": "write",
        "thinking_enabled": true,
        "initial_project_snapshot": {
            "worktree_snapshots": [{
                "worktree_path": WORKSPACE,
                "git_state": {
                    "remote_url": "https://example.invalid/synthetic.git",
                    "head_sha": "0000000000000000000000000000000000000001",
                    "current_branch": "synthetic-branch",
                    "diff": null
                }
            }],
            "timestamp": "2026-01-02T03:00:00Z"
        },
        "messages": [
            {"User": {"id": "u-1", "content": [
                {"Text": "Rename the synthetic helper"},
                {"Mention": {"uri": {"File": {"abs_path": "/synthetic/zed-workspace/lib.rs"}},
                             "content": "fn synthetic_helper() {}"}},
                {"Image": {"source": "AAAA"}}
            ]}},
            {"Agent": {
                "content": [
                    {"Thinking": {"text": "Synthetic reasoning", "signature": "sig"}},
                    {"RedactedThinking": "opaque"},
                    {"Text": "Reading the file."},
                    {"ToolUse": {"id": "call-1", "name": "read_file", "raw_input": "{\"path\":\"lib.rs\"}",
                                 "input": {"type": "json", "value": {"path": "lib.rs"}},
                                 "is_input_complete": true, "thought_signature": null}},
                    {"ToolUse": {"id": "call-2", "name": "apply_patch", "raw_input": "*** synthetic patch",
                                 "input": {"type": "text", "value": "*** synthetic patch"},
                                 "is_input_complete": true, "thought_signature": null}},
                    {"FutureContent": {"synthetic": true}}
                ],
                "tool_results": {
                    "call-1": {"tool_use_id": "call-1", "tool_name": "read_file", "is_error": false,
                               "content": [{"Text": "fn synthetic_helper() {}"}], "output": null},
                    "call-2": {"tool_use_id": "call-2", "tool_name": "apply_patch", "is_error": true,
                               "content": "synthetic patch failed", "output": null},
                    "call-9": {"tool_use_id": "call-9", "tool_name": "terminal", "is_error": false,
                               "content": [{"type": "text", "text": "synthetic orphan output"}], "output": null}
                },
                "reasoning_details": null
            }},
            "Resume",
            {"Compaction": {"Summary": "Synthetic summary of the thread so far"}},
            {"Agent": {"content": [{"Text": "Renamed it."}], "tool_results": {}, "reasoning_details": null}},
            {"FutureMessage": {"synthetic": true}}
        ]
    })
}

/// A legacy `SerializedThread` 0.2.0, as the LMDB store and the first
/// `threads.db` rows hold: segments, a tool use with its result on the same
/// message, and a system message.
pub fn legacy_thread_v0_2() -> Value {
    json!({
        "version": "0.2.0",
        "summary": "Synthetic legacy thread",
        "updated_at": "2025-05-01T10:00:00Z",
        "initial_project_snapshot": {
            "worktree_snapshots": [{"worktree_path": WORKSPACE, "git_state": null}],
            "unsaved_buffer_paths": [],
            "timestamp": "2025-05-01T09:59:00Z"
        },
        "model": {"provider": "synthetic-provider", "model": "synthetic-legacy-model"},
        "messages": [
            {"id": 0, "role": "system", "segments": [{"type": "text", "text": "Synthetic system prompt"}]},
            {"id": 1, "role": "user", "segments": [{"type": "text", "text": "Synthetic legacy question"}],
             "tool_uses": [], "tool_results": [], "context": "", "creases": [], "is_hidden": false},
            {"id": 2, "role": "assistant", "segments": [
                {"type": "thinking", "text": "Synthetic legacy reasoning", "signature": null},
                {"type": "RedactedThinking", "data": "opaque"},
                {"type": "text", "text": "Synthetic legacy answer"}
             ],
             "tool_uses": [{"id": "legacy-call-1", "name": "list_directory", "input": {"path": "."}}],
             "tool_results": [{"tool_use_id": "legacy-call-1", "is_error": false,
                               "content": "synthetic listing", "output": null}],
             "context": "", "creases": [], "is_hidden": false}
        ]
    })
}

/// A legacy `SerializedThread` 0.1.0: the tool result is on the next user
/// message, which Zed's upgrade folds into the assistant message.
pub fn legacy_thread_v0_1() -> Value {
    json!({
        "version": "0.1.0",
        "summary": "Synthetic 0.1.0 thread",
        "updated_at": "2025-04-01T10:00:00Z",
        "messages": [
            {"id": 1, "role": "user", "segments": [{"type": "text", "text": "Synthetic 0.1.0 question"}]},
            {"id": 2, "role": "assistant", "segments": [{"type": "text", "text": "Calling a tool"}],
             "tool_uses": [{"id": "v01-call", "name": "grep", "input": {"regex": "synthetic"}}]},
            {"id": 3, "role": "user", "segments": [],
             "tool_results": [{"tool_use_id": "v01-call", "is_error": false,
                               "content": {"Text": "synthetic match"}, "output": null}]}
        ]
    })
}

/// An unversioned legacy thread (`LegacySerializedThread`): `text` in
/// place of `segments`.
pub fn legacy_thread_unversioned() -> Value {
    json!({
        "summary": "Synthetic unversioned thread",
        "updated_at": "2025-02-01T10:00:00Z",
        "messages": [
            {"id": 1, "role": "user", "text": "Synthetic unversioned question"},
            {"id": 2, "role": "assistant", "text": "Synthetic unversioned answer"}
        ]
    })
}

/// zstd-compress `value`'s JSON, as Zed does (level 3).
pub fn zstd_json(value: &Value) -> Vec<u8> {
    zstd::encode_all(value.to_string().as_bytes(), 3).expect("zstd-compress a fixture")
}

/// Write `<threads>/threads.db` with Zed's current schema: [`THREAD_ID`]
/// ([`db_thread`], zstd, two folder paths given in reverse sorted order),
/// [`LEGACY_THREAD_ID`] ([`legacy_thread_v0_2`], plain JSON) and
/// [`EMPTY_THREAD_ID`] (no messages). Returns the database's path.
pub fn write_threads_db(threads: &Path) -> PathBuf {
    std::fs::create_dir_all(threads).expect("create the threads directory");
    let path = threads.join("threads.db");
    let connection = rusqlite::Connection::open(&path).expect("create threads.db");
    connection
        .execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, summary TEXT NOT NULL, \
             updated_at TEXT NOT NULL, data_type TEXT NOT NULL, data BLOB NOT NULL, \
             parent_id TEXT, folder_paths TEXT, folder_paths_order TEXT, created_at TEXT);",
        )
        .expect("create the threads table");
    let empty = json!({"version": "0.3.0", "title": "Empty", "updated_at": "2026-01-01T00:00:00Z", "messages": []});
    // `PathList::new([WORKSPACE, "/synthetic/a-second-folder"])`: sorted, the
    // order naming each one's original index.
    let folders = format!("/synthetic/a-second-folder\n{WORKSPACE}");
    // (id, updated_at, data_type, data, folder_paths, folder_paths_order,
    // created_at)
    type Row<'a> = (
        &'a str,
        &'a str,
        &'a str,
        Vec<u8>,
        Option<&'a str>,
        Option<&'a str>,
        &'a str,
    );
    let rows: [Row<'_>; 3] = [
        (
            THREAD_ID,
            "2026-01-02T03:04:05Z",
            "zstd",
            zstd_json(&db_thread()),
            Some(&folders),
            Some("1,0"),
            "2026-01-02T03:00:00Z",
        ),
        (
            LEGACY_THREAD_ID,
            "2025-05-01T10:00:00Z",
            "json",
            legacy_thread_v0_2().to_string().into_bytes(),
            None,
            None,
            "2025-05-01T10:00:00Z",
        ),
        (
            EMPTY_THREAD_ID,
            "2026-01-01T00:00:00Z",
            "zstd",
            zstd_json(&empty),
            None,
            None,
            "2026-01-01T00:00:00Z",
        ),
    ];
    for (id, updated_at, data_type, data, paths, order, created_at) in rows {
        connection
            .execute(
                "INSERT INTO threads (id, summary, updated_at, data_type, data, parent_id, \
                 folder_paths, folder_paths_order, created_at) \
                 VALUES (?1, 'Synthetic', ?2, ?3, ?4, NULL, ?5, ?6, ?7)",
                rusqlite::params![id, updated_at, data_type, data, paths, order, created_at],
            )
            .expect("insert a thread");
    }
    path
}

/// Write `<threads>/threads.db` with the first schema (no `parent_id`,
/// `folder_paths` or `created_at`), holding [`legacy_thread_v0_1`] and
/// [`legacy_thread_unversioned`].
pub fn write_first_schema_threads_db(threads: &Path) -> PathBuf {
    std::fs::create_dir_all(threads).expect("create the threads directory");
    let path = threads.join("threads.db");
    let connection = rusqlite::Connection::open(&path).expect("create threads.db");
    connection
        .execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, summary TEXT NOT NULL, \
             updated_at TEXT NOT NULL, data_type TEXT NOT NULL, data BLOB NOT NULL);",
        )
        .expect("create the threads table");
    for (id, thread) in [
        ("v01", legacy_thread_v0_1()),
        ("v00", legacy_thread_unversioned()),
    ] {
        connection
            .execute(
                "INSERT INTO threads VALUES (?1, 'Synthetic', ?2, 'zstd', ?3)",
                rusqlite::params![id, thread["updated_at"].as_str(), zstd_json(&thread)],
            )
            .expect("insert a thread");
    }
    path
}

/// A thread id as `heed::types::SerdeBincode<ThreadId>` encodes it:
/// bincode's `u64` little-endian length, then the UTF-8 bytes.
pub fn bincode_key(id: &str) -> Vec<u8> {
    let mut key = (id.len() as u64).to_le_bytes().to_vec();
    key.extend_from_slice(id.as_bytes());
    key
}

/// Write `<threads>/threads-db.1.mdb/data.mdb` holding [`LMDB_THREAD_IDS`]:
/// the first [`legacy_thread_v0_2`] padded past an overflow page's
/// threshold, the second [`legacy_thread_unversioned`]. Returns its path.
pub fn write_lmdb_store(threads: &Path) -> PathBuf {
    let path = threads.join("threads-db.1.mdb/data.mdb");
    let mut big = legacy_thread_v0_2();
    // A value larger than a node may hold goes to overflow pages.
    big["padding"] = json!("synthetic ".repeat(800));
    let entries = vec![
        (
            bincode_key(LMDB_THREAD_IDS[0]),
            big.to_string().into_bytes(),
        ),
        (
            bincode_key(LMDB_THREAD_IDS[1]),
            legacy_thread_unversioned().to_string().into_bytes(),
        ),
    ];
    write_lmdb(&path, 4096, Some("threads"), &entries);
    std::fs::write(path.with_file_name("lock.mdb"), [0u8; 64]).expect("write lock.mdb");
    path
}

/// LMDB's page header size and node header size (see [`super::lmdb`]).
const PAGE_HEADER: usize = 16;
const NODE_HEADER: usize = 8;

fn even(size: usize) -> usize {
    (size + 1) & !1
}

/// One node to place in a page.
struct Node {
    key: Vec<u8>,
    /// Leaf data (inline, or the overflow page number), or nothing for a
    /// branch node.
    data: Vec<u8>,
    flags: u16,
    /// `mn_lo`/`mn_hi`: the data size of a leaf node; the child page of a
    /// branch node (with `flags` holding its high bits).
    size_or_page: u64,
}

impl Node {
    fn size(&self) -> usize {
        even(NODE_HEADER + self.key.len() + self.data.len())
    }
}

fn page_header(page: &mut [u8], number: u64, flags: u16) {
    page[0..8].copy_from_slice(&number.to_le_bytes());
    page[10..12].copy_from_slice(&flags.to_le_bytes());
}

/// A branch or leaf page holding `nodes` in order.
fn node_page(page_size: usize, number: u64, flags: u16, nodes: &[Node]) -> Vec<u8> {
    let mut page = vec![0u8; page_size];
    page_header(&mut page, number, flags);
    let mut upper = page_size;
    for (index, node) in nodes.iter().enumerate() {
        upper -= node.size();
        let lo = (node.size_or_page & 0xffff) as u16;
        let hi = ((node.size_or_page >> 16) & 0xffff) as u16;
        let node_flags = if flags == 0x01 {
            ((node.size_or_page >> 32) & 0xffff) as u16
        } else {
            node.flags
        };
        page[upper..upper + 2].copy_from_slice(&lo.to_le_bytes());
        page[upper + 2..upper + 4].copy_from_slice(&hi.to_le_bytes());
        page[upper + 4..upper + 6].copy_from_slice(&node_flags.to_le_bytes());
        page[upper + 6..upper + 8].copy_from_slice(&(node.key.len() as u16).to_le_bytes());
        let key_end = upper + NODE_HEADER + node.key.len();
        page[upper + NODE_HEADER..key_end].copy_from_slice(&node.key);
        page[key_end..key_end + node.data.len()].copy_from_slice(&node.data);
        let pointer = PAGE_HEADER + 2 * index;
        page[pointer..pointer + 2].copy_from_slice(&(upper as u16).to_le_bytes());
    }
    let lower = PAGE_HEADER + 2 * nodes.len();
    assert!(lower <= upper, "fixture nodes overflow their page");
    page[12..14].copy_from_slice(&(lower as u16).to_le_bytes());
    page[14..16].copy_from_slice(&(upper as u16).to_le_bytes());
    page
}

/// An `MDB_db` record.
fn db_record(pad: u32, flags: u16, depth: u16, counts: [u64; 4], root: u64) -> Vec<u8> {
    let mut record = Vec::with_capacity(48);
    record.extend_from_slice(&pad.to_le_bytes());
    record.extend_from_slice(&flags.to_le_bytes());
    record.extend_from_slice(&depth.to_le_bytes());
    for count in counts {
        record.extend_from_slice(&count.to_le_bytes());
    }
    record.extend_from_slice(&root.to_le_bytes());
    record
}

fn meta_page(page_size: usize, number: u64, main: &[u8], last_page: u64, txnid: u64) -> Vec<u8> {
    let mut page = vec![0u8; page_size];
    page_header(&mut page, number, 0x08);
    let mut body = Vec::new();
    body.extend_from_slice(&0xBEEF_C0DEu32.to_le_bytes());
    body.extend_from_slice(&1u32.to_le_bytes());
    body.extend_from_slice(&0u64.to_le_bytes());
    body.extend_from_slice(&(1u64 << 30).to_le_bytes());
    // The free-page database: empty, its `md_pad` the page size, flags
    // `MDB_INTEGERKEY`.
    body.extend_from_slice(&db_record(page_size as u32, 0x08, 0, [0; 4], u64::MAX));
    body.extend_from_slice(main);
    body.extend_from_slice(&last_page.to_le_bytes());
    body.extend_from_slice(&txnid.to_le_bytes());
    page[PAGE_HEADER..PAGE_HEADER + body.len()].copy_from_slice(&body);
    page
}

/// Write an LMDB data file at `path`, as `mdb_env_open` and one committed
/// write transaction would leave it: two meta pages (the second current),
/// then the main database's leaf, which names the database `name` (or, with
/// no name, holds `entries` itself), then that database's leaves (under a
/// branch page when there are several), then overflow pages for the values
/// too large for a node. Keys must be distinct; they are written sorted.
pub fn write_lmdb(
    path: &Path,
    page_size: usize,
    name: Option<&str>,
    entries: &[(Vec<u8>, Vec<u8>)],
) {
    let mut entries: Vec<&(Vec<u8>, Vec<u8>)> = entries.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    // `me_nodemax`: a leaf node larger than this keeps its value in
    // overflow pages (`mdb_leaf_size`).
    let node_max = (((page_size - PAGE_HEADER) / 2) & !1) - 2;
    let first_leaf: u64 = if name.is_some() { 3 } else { 2 };
    // Pack the leaves first: a node's size does not depend on where its
    // overflow pages are.
    let mut big = vec![false; entries.len()];
    let mut leaves: Vec<Vec<usize>> = vec![Vec::new()];
    let mut used = 0usize;
    for (index, (key, value)) in entries.iter().enumerate() {
        big[index] = NODE_HEADER + key.len() + value.len() > node_max;
        let size = even(NODE_HEADER + key.len() + if big[index] { 8 } else { value.len() }) + 2;
        if used + size > page_size - PAGE_HEADER && !leaves.last().is_some_and(Vec::is_empty) {
            leaves.push(Vec::new());
            used = 0;
        }
        leaves.last_mut().expect("a leaf").push(index);
        used += size;
    }
    if entries.is_empty() {
        leaves.clear();
    }
    let branch = leaves.len() > 1;
    let mut next_page = first_leaf + leaves.len() as u64 + u64::from(branch);
    let mut overflow_pages: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut nodes: Vec<Node> = Vec::new();
    for (index, (key, value)) in entries.iter().enumerate() {
        if big[index] {
            let count = (PAGE_HEADER + value.len()).div_ceil(page_size);
            let mut pages = vec![0u8; count * page_size];
            page_header(&mut pages, next_page, 0x04);
            pages[12..16].copy_from_slice(&(count as u32).to_le_bytes());
            pages[PAGE_HEADER..PAGE_HEADER + value.len()].copy_from_slice(value);
            nodes.push(Node {
                key: key.clone(),
                data: next_page.to_le_bytes().to_vec(),
                flags: 0x01,
                size_or_page: value.len() as u64,
            });
            overflow_pages.push((next_page, pages));
            next_page += count as u64;
        } else {
            nodes.push(Node {
                key: key.clone(),
                data: value.clone(),
                flags: 0,
                size_or_page: value.len() as u64,
            });
        }
    }
    let total_pages = next_page;
    let mut file = vec![0u8; 0];
    let leaf_pages: Vec<Vec<u8>> = leaves
        .iter()
        .enumerate()
        .map(|(number, indices)| {
            let leaf_nodes: Vec<Node> = indices
                .iter()
                .map(|&index| Node {
                    key: nodes[index].key.clone(),
                    data: nodes[index].data.clone(),
                    flags: nodes[index].flags,
                    size_or_page: nodes[index].size_or_page,
                })
                .collect();
            node_page(page_size, first_leaf + number as u64, 0x02, &leaf_nodes)
        })
        .collect();
    let root = match (leaves.len(), branch) {
        (0, _) => u64::MAX,
        (_, false) => first_leaf,
        (count, true) => first_leaf + count as u64,
    };
    let overflow_count: u64 =
        overflow_pages.iter().map(|(_, pages)| (pages.len() / page_size) as u64).sum();
    let data_db = db_record(
        0,
        0,
        if leaves.is_empty() {
            0
        } else if branch {
            2
        } else {
            1
        },
        [
            u64::from(branch),
            leaves.len() as u64,
            overflow_count,
            entries.len() as u64,
        ],
        root,
    );
    let main = match name {
        Some(name) => {
            let main_leaf = node_page(
                page_size,
                2,
                0x02,
                &[Node {
                    key: name.as_bytes().to_vec(),
                    data: data_db.clone(),
                    flags: 0x02,
                    size_or_page: data_db.len() as u64,
                }],
            );
            (db_record(0, 0, 1, [0, 1, 0, 1], 2), Some(main_leaf))
        }
        None => (data_db, None),
    };
    file.extend(meta_page(
        page_size,
        0,
        &db_record(0, 0, 0, [0; 4], u64::MAX),
        1,
        0,
    ));
    file.extend(meta_page(page_size, 1, &main.0, total_pages - 1, 1));
    if let Some(main_leaf) = main.1 {
        file.extend(main_leaf);
    }
    for page in leaf_pages {
        file.extend(page);
    }
    if branch {
        let branch_nodes: Vec<Node> = leaves
            .iter()
            .enumerate()
            .map(|(number, indices)| Node {
                // A branch page's first key is empty (`mdb_page_split`).
                key: if number == 0 {
                    Vec::new()
                } else {
                    nodes[indices[0]].key.clone()
                },
                data: Vec::new(),
                flags: 0,
                size_or_page: first_leaf + number as u64,
            })
            .collect();
        file.extend(node_page(
            page_size,
            first_leaf + leaves.len() as u64,
            0x01,
            &branch_nodes,
        ));
    }
    for (_, pages) in overflow_pages {
        file.extend(pages);
    }
    assert_eq!(
        file.len(),
        total_pages as usize * page_size,
        "fixture page accounting"
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create the LMDB directory");
    }
    std::fs::write(path, file).expect("write data.mdb");
}

/// A `SavedTextThread` 0.4.0: a user message with a slash command's output
/// in it, an assistant message with a thinking section, a system message.
pub fn text_thread() -> Value {
    let user = "Explain the synthetic module\n";
    let slash = "```lib.rs\nfn synthetic_helper() {}\n```\n";
    let thought = "<think>Synthetic text-thread reasoning</think>\n";
    let answer = "It defines one helper.\n";
    let system = "Synthetic system note\n";
    let text = format!("{user}{slash}{thought}{answer}{system}");
    let user_start = 0;
    let assistant_start = user.len() + slash.len();
    let system_start = assistant_start + thought.len() + answer.len();
    let lamport = |value: u64| json!({"replica_id": 0, "value": value});
    json!({
        "id": TEXT_THREAD_ID,
        "zed": "context",
        "version": "0.4.0",
        "text": text,
        "summary": "Synthetic text thread",
        "messages": [
            {"id": lamport(0), "start": user_start, "metadata": {"role": "user", "status": "Done", "timestamp": lamport(0)}},
            {"id": lamport(1), "start": assistant_start, "metadata": {"role": "assistant", "status": "Done", "timestamp": lamport(1)}},
            {"id": lamport(2), "start": system_start, "metadata": {"role": "system", "status": "Done", "timestamp": lamport(2)}}
        ],
        "slash_command_output_sections": [
            {"range": {"start": user.len(), "end": user.len() + slash.len()}, "icon": "File", "label": "lib.rs", "metadata": null}
        ],
        "thought_process_output_sections": [
            {"range": {"start": assistant_start, "end": assistant_start + thought.len()}}
        ]
    })
}

/// A `SavedContextV0_3_0`: messages with `message_metadata` by id.
pub fn text_thread_v0_3() -> Value {
    let text = "Synthetic old question\nSynthetic old answer\n";
    json!({
        "id": null,
        "zed": "context",
        "version": "0.3.0",
        "text": text,
        "summary": "Synthetic 0.3.0 text thread",
        "messages": [{"id": 0, "start": 0}, {"id": 1, "start": 23}],
        "message_metadata": {"0": {"role": "user", "status": "Done"}, "1": {"role": "assistant", "status": "Done"}},
        "slash_command_output_sections": []
    })
}

/// Write `document` as `<conversations>/<name>.zed.json`; returns its path.
pub fn write_text_thread(conversations: &Path, name: &str, document: &Value) -> PathBuf {
    std::fs::create_dir_all(conversations).expect("create the conversations directory");
    let path = conversations.join(format!("{name}.zed.json"));
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(document).expect("serialize"),
    )
    .expect("write a text thread");
    path
}
