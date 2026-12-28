// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device facts a heartbeat carries where the board has them
//! (`specs/Voice-Apps.md` § Health): its temperature and Wi-Fi signal.
//! A board has no battery or charger, so those fields stay out.

use std::path::PathBuf;

/// Where the facts are read from; tests point these at fixture files.
#[derive(Debug, Clone)]
pub struct DeviceProbe {
    /// Millidegrees Celsius, as Linux thermal zones report.
    pub thermal: Option<PathBuf>,
    /// `/proc/net/wireless`.
    pub wireless: Option<PathBuf>,
}

impl DeviceProbe {
    /// The Linux defaults.
    pub fn linux() -> Self {
        Self {
            thermal: Some(PathBuf::from("/sys/class/thermal/thermal_zone0/temp")),
            wireless: Some(PathBuf::from("/proc/net/wireless")),
        }
    }

    /// No facts (fixtures).
    pub fn none() -> Self {
        Self {
            thermal: None,
            wireless: None,
        }
    }

    pub fn temperature_c(&self) -> Option<f32> {
        let text = std::fs::read_to_string(self.thermal.as_ref()?).ok()?;
        let milli: i64 = text.trim().parse().ok()?;
        Some(milli as f32 / 1000.0)
    }

    /// The first interface's signal level in dBm.
    pub fn rssi_dbm(&self) -> Option<i32> {
        let text = std::fs::read_to_string(self.wireless.as_ref()?).ok()?;
        parse_wireless(&text)
    }
}

/// `/proc/net/wireless`: two header lines, then one line per interface:
/// `wlan0: 0000   54.  -56.  -256 ...`; the level is the fourth field.
fn parse_wireless(text: &str) -> Option<i32> {
    let line = text.lines().nth(2)?;
    let field = line.split_whitespace().nth(3)?;
    let level: f32 = field.trim_end_matches('.').parse().ok()?;
    Some(level as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_are_read_where_present() {
        let dir = tempfile::tempdir().unwrap();
        let thermal = dir.path().join("temp");
        std::fs::write(&thermal, "48500\n").unwrap();
        let wireless = dir.path().join("wireless");
        std::fs::write(
            &wireless,
            "Inter-| sta-|   Quality        |   Discarded packets\n face | tus | link level noise |  nwid  crypt\n wlan0: 0000   54.  -56.  -256        0      0\n",
        )
        .unwrap();
        let probe = DeviceProbe {
            thermal: Some(thermal),
            wireless: Some(wireless),
        };
        assert_eq!(probe.temperature_c(), Some(48.5));
        assert_eq!(probe.rssi_dbm(), Some(-56));
        assert_eq!(DeviceProbe::none().temperature_c(), None);
        assert_eq!(parse_wireless("a\nb\n"), None);
    }
}
