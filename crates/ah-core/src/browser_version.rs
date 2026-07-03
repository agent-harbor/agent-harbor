// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runtime browser-version parsing and supported-range enforcement helpers.

use std::fmt;

pub const SUPPORTED_CHROMIUM_MAJOR_MIN: u64 = 130;
pub const SUPPORTED_CHROMIUM_MAJOR_MAX: u64 = 133;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserMajorRange {
    pub min: u64,
    pub max: u64,
}

impl BrowserMajorRange {
    pub const fn new(min: u64, max: u64) -> Self {
        Self { min, max }
    }
}

impl fmt::Display for BrowserMajorRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.min, self.max)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserVersion {
    pub raw: String,
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub build: Option<u64>,
}

impl fmt::Display for BrowserVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.raw)
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BrowserVersionError {
    #[error("unable to parse browser version from `{raw}`")]
    Unparseable { raw: String },

    #[error(
        "unsupported Chromium version {detected}; supported Chromium major range is {supported_range}"
    )]
    Unsupported {
        detected: BrowserVersion,
        supported_range: BrowserMajorRange,
    },
}

pub fn supported_chromium_major_range() -> BrowserMajorRange {
    BrowserMajorRange::new(SUPPORTED_CHROMIUM_MAJOR_MIN, SUPPORTED_CHROMIUM_MAJOR_MAX)
}

pub fn parse_browser_version(raw: &str) -> Result<BrowserVersion, BrowserVersionError> {
    let version = raw
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|token| token.chars().filter(|ch| *ch == '.').count() >= 2)
        .ok_or_else(|| BrowserVersionError::Unparseable {
            raw: raw.to_owned(),
        })?;

    let parts: Vec<&str> = version.split('.').collect();
    if !(parts.len() == 3 || parts.len() == 4) || parts.iter().any(|part| part.is_empty()) {
        return Err(BrowserVersionError::Unparseable {
            raw: raw.to_owned(),
        });
    }

    let parse_part = |value: &str| -> Result<u64, BrowserVersionError> {
        value.parse::<u64>().map_err(|_| BrowserVersionError::Unparseable {
            raw: raw.to_owned(),
        })
    };

    let major = parse_part(parts[0])?;
    let minor = parse_part(parts[1])?;
    let patch = parse_part(parts[2])?;
    let build = parts.get(3).map(|value| parse_part(value)).transpose()?;

    Ok(BrowserVersion {
        raw: raw.trim().to_owned(),
        major,
        minor,
        patch,
        build,
    })
}

pub fn ensure_supported_chromium_version(
    version: &BrowserVersion,
    supported_range: BrowserMajorRange,
) -> Result<(), BrowserVersionError> {
    if version.major < supported_range.min || version.major > supported_range.max {
        return Err(BrowserVersionError::Unsupported {
            detected: version.clone(),
            supported_range,
        });
    }
    Ok(())
}
