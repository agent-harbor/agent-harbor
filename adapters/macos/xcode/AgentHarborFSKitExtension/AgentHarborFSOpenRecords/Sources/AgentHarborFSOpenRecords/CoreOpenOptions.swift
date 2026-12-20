// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The options the FSKit volume passes to the AgentHarborFS core when it opens
// a handle for a set of open modes: both for the open record `openItem`
// creates and for the transient handle a read or write opens when the caller
// holds no record that allows it
// (specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md § Open Records).

extension OpenRecordModes {
    /// The modes a read needs from the handle it runs on.
    public static let neededForRead: OpenRecordModes = .read

    /// The modes a write needs from the handle it runs on. The core checks
    /// only a handle's write flag before writing through it, so a write never
    /// needs a handle opened for reading as well; asking for read access too
    /// would make the open fail for a caller that may write the file but not
    /// read it, as open(2) with `O_WRONLY` succeeds for that caller.
    public static let neededForWrite: OpenRecordModes = .write

    /// The options JSON of the core's `af_open` and `af_open_by_id` for a
    /// handle opened with these modes: `read` and `write` follow the `.read`
    /// and `.write` bits, and `create` and `truncate` are false, because
    /// FSKit creates a file in `createItem` and truncates it through
    /// `setAttributes`, never through an open.
    ///
    /// Bits other than `.read` and `.write` grant no access: the core has no
    /// option for them.
    public var coreOpenOptionsJSON: String {
        "{\"read\":\(contains(.read)),\"write\":\(contains(.write)),\"create\":false,\"truncate\":false}"
    }
}
