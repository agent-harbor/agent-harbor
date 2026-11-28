// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The limits page's per-user state: the chosen sort order
//! (`specs/Account-Limits-Dashboard.md` § "TUI limits page", "Columns and
//! order": "the choice is kept with the TUI's other per-user state").
//!
//! The WebUI keeps its choice in the browser's storage; the TUI keeps it in
//! `tui-state.toml` beside the user configuration (`$AH_HOME`, else the
//! per-user configuration directory's `agent-harbor/`), a small file the TUI
//! owns and rewrites whole, so it never edits the configuration file an
//! operator writes. The order is stored by the WebUI's spelling
//! ([`DenseOrder::key`]); a value this version does not know reads as the
//! default.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ah_account_limits_hub::dense::DenseOrder;

/// The file's name in the Agent Harbor configuration directory.
pub const TUI_STATE_FILE: &str = "tui-state.toml";

/// The TOML table and key the order is stored under.
const TABLE: &str = "account-limits";
const SORT_KEY: &str = "sort";

/// Where the page's sort order is kept.
pub trait OrderPreference: Send + Sync {
    /// The stored order; `None` when none is stored or it cannot be read.
    fn load(&self) -> Option<DenseOrder>;
    /// Store `order`; the error says why it was not stored.
    fn save(&self, order: DenseOrder) -> Result<(), String>;
}

/// The order in `tui-state.toml` at `path`.
#[derive(Debug, Clone)]
pub struct TuiStateFile {
    path: PathBuf,
}

impl TuiStateFile {
    /// The file at `path`.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The user's file: [`TUI_STATE_FILE`] in `ah_core`'s Agent Harbor
    /// configuration directory (`$AH_HOME` first). `None` when there is no
    /// resolvable home.
    pub fn for_user() -> Option<Self> {
        ah_core::user_home::ah_base_config_dir().map(|dir| Self::at(dir.join(TUI_STATE_FILE)))
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read_table(&self) -> Option<toml::Table> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        text.parse::<toml::Table>().ok()
    }
}

impl OrderPreference for TuiStateFile {
    fn load(&self) -> Option<DenseOrder> {
        let table = self.read_table()?;
        let sort = table.get(TABLE)?.as_table()?.get(SORT_KEY)?.as_str()?;
        DenseOrder::from_key(sort)
    }

    fn save(&self, order: DenseOrder) -> Result<(), String> {
        // Keep whatever else the file holds; an unreadable file is replaced.
        let mut table = self.read_table().unwrap_or_default();
        let section = table
            .entry(TABLE.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !section.is_table() {
            *section = toml::Value::Table(toml::Table::new());
        }
        if let Some(section) = section.as_table_mut() {
            section.insert(
                SORT_KEY.to_string(),
                toml::Value::String(order.key().to_string()),
            );
        }
        let text = toml::to_string(&table).map_err(|error| format!("encode: {error}"))?;
        let dir = self
            .path
            .parent()
            .ok_or_else(|| "the state file has no directory".to_string())?;
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        // Written beside and renamed over, so a reader never sees half a file.
        let temp = tempfile::NamedTempFile::new_in(dir)
            .map_err(|error| format!("{}: {error}", dir.display()))?;
        std::fs::write(temp.path(), text)
            .map_err(|error| format!("{}: {error}", temp.path().display()))?;
        temp.persist(&self.path)
            .map_err(|error| format!("{}: {error}", self.path.display()))?;
        Ok(())
    }
}

/// An order kept in memory only (tests, and a TUI with no home).
#[derive(Debug, Default)]
pub struct MemoryOrder(Mutex<Option<DenseOrder>>);

impl OrderPreference for MemoryOrder {
    fn load(&self) -> Option<DenseOrder> {
        *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn save(&self, order: DenseOrder) -> Result<(), String> {
        *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(order);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! The state file over a real temporary directory.

    use super::*;

    /// The order survives a new reader, the file's other keys survive a save,
    /// and an unknown or missing value reads as nothing stored.
    #[test]
    fn the_order_is_kept_in_the_state_file() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("nested").join(TUI_STATE_FILE);
        let file = TuiStateFile::at(&path);
        assert_eq!(file.load(), None, "no file");
        file.save(DenseOrder::NearestReset).expect("saved");
        assert_eq!(
            TuiStateFile::at(&path).load(),
            Some(DenseOrder::NearestReset)
        );

        std::fs::write(
            &path,
            "[other]\nkept = 1\n\n[account-limits]\nsort = \"a later order\"\n",
        )
        .expect("write");
        assert_eq!(file.load(), None, "an unknown order");
        file.save(DenseOrder::Age).expect("saved");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("kept = 1"), "{text}");
        assert_eq!(file.load(), Some(DenseOrder::Age));

        std::fs::write(&path, "not toml [").expect("write");
        assert_eq!(file.load(), None, "an unreadable file");
        file.save(DenseOrder::Provider).expect("an unreadable file is replaced");
        assert_eq!(file.load(), Some(DenseOrder::Provider));
    }
}
