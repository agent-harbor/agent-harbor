// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared string grammar for starting-point selectors forwarded through
//! legacy `from_snapshot` plumbing.

use ah_domain_types::starting_point::StartingPointMode;

/// Well-known selector modes that carry repository context as `<mode>:<repo>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartingPointSelectorMode {
    Auto,
    Clean,
    Dirty,
}

impl StartingPointSelectorMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Clean => "clean",
            Self::Dirty => "dirty",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "clean" => Some(Self::Clean),
            "dirty" => Some(Self::Dirty),
            _ => None,
        }
    }
}

/// Encode a CLI starting-point mode as the selector string expected by launch
/// and workspace-preparation paths.
///
/// Mode selectors include the repository (`auto:<repo>`, `clean:<repo>`,
/// `dirty:<repo>`) so downstream resolvers do not have to infer it from an
/// unrelated request field. Specific IDs are returned verbatim.
pub fn encode_starting_point_mode_selector(mode: &StartingPointMode, repository: &str) -> String {
    match mode {
        StartingPointMode::Auto => {
            encode_mode_selector(StartingPointSelectorMode::Auto, repository)
        }
        StartingPointMode::Clean => {
            encode_mode_selector(StartingPointSelectorMode::Clean, repository)
        }
        StartingPointMode::Dirty => {
            encode_mode_selector(StartingPointSelectorMode::Dirty, repository)
        }
        StartingPointMode::Specific(id) => id.as_str().to_owned(),
    }
}

pub fn encode_mode_selector(mode: StartingPointSelectorMode, repository: &str) -> String {
    format!("{}:{repository}", mode.as_str())
}

/// Return the explicit mode from a bare (`clean`) or repository-qualified
/// (`clean:/repo`) selector.
pub fn selector_mode(selector: &str) -> Option<StartingPointSelectorMode> {
    if let Some((mode, _repository)) = selector.split_once(':') {
        return StartingPointSelectorMode::parse(mode);
    }
    StartingPointSelectorMode::parse(selector)
}

/// Return the repository carried by a repository-qualified selector.
pub fn selector_repository(selector: &str) -> Option<&str> {
    selector.split_once(':').and_then(|(mode, repository)| {
        StartingPointSelectorMode::parse(mode)?;
        (!repository.is_empty()).then_some(repository)
    })
}

/// Normalize a selector to its mode keyword when it uses the shared
/// repository-qualified grammar; specific IDs are returned unchanged.
pub fn normalize_selector(selector: &str) -> &str {
    selector
        .split_once(':')
        .and_then(|(mode, _repository)| StartingPointSelectorMode::parse(mode).map(|m| m.as_str()))
        .unwrap_or(selector)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::starting_point::StartingPointId;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_log(test_name: &str) -> std::path::PathBuf {
        let log_dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-core-starting-point");
        std::fs::create_dir_all(&log_dir).expect("create starting-point selector test log dir");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = log_dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        std::fs::write(&path, format!("test={test_name}\n"))
            .expect("write starting-point selector test log");
        path
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_selector_encodes_modes_and_preserves_specific_ids() {
        let log_path =
            unique_log("starting_point_selector_encodes_modes_and_preserves_specific_ids");

        assert_eq!(
            encode_starting_point_mode_selector(&StartingPointMode::Auto, "/repos/project"),
            "auto:/repos/project",
            "log={}",
            log_path.display()
        );
        assert_eq!(
            encode_starting_point_mode_selector(&StartingPointMode::Clean, "/repos/project"),
            "clean:/repos/project",
            "log={}",
            log_path.display()
        );
        assert_eq!(
            encode_starting_point_mode_selector(&StartingPointMode::Dirty, "/repos/project"),
            "dirty:/repos/project",
            "log={}",
            log_path.display()
        );
        assert_eq!(
            encode_starting_point_mode_selector(
                &StartingPointMode::Specific(StartingPointId::new("sp-specific")),
                "/repos/project"
            ),
            "sp-specific",
            "log={}",
            log_path.display()
        );

        std::fs::write(
            &log_path,
            b"auto=auto:/repos/project\nclean=clean:/repos/project\ndirty=dirty:/repos/project\nspecific=sp-specific\n",
        )
        .expect("write starting-point selector test result log");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_selector_parses_repository_qualified_modes() {
        let log_path = unique_log("starting_point_selector_parses_repository_qualified_modes");

        assert_eq!(
            selector_mode("auto:/repos/project"),
            Some(StartingPointSelectorMode::Auto),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            selector_mode("clean"),
            Some(StartingPointSelectorMode::Clean),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            selector_repository("dirty:https://github.com/example/repo.git"),
            Some("https://github.com/example/repo.git"),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            selector_repository("sp-specific"),
            None,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            normalize_selector("clean:/repos/project"),
            "clean",
            "log={}",
            log_path.display()
        );

        std::fs::write(
            &log_path,
            b"mode=auto\nbare=clean\nrepo=https://github.com/example/repo.git\nnormalized=clean\n",
        )
        .expect("write starting-point selector parse test result log");
    }
}
