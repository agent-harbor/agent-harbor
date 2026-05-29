// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capture device discovery, selection, and platform diagnostics.

use crate::backend::AudioInput;
use crate::recorder::AudioRecorder;
use crate::{Result, VoiceError};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CPAL_DEVICE_ENUMERATION_TIMEOUT: Duration = Duration::from_secs(5);

/// Runtime state for an input device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureDeviceState {
    Available,
    Unavailable,
    PermissionDenied,
}

/// Stable-enough device descriptor for diagnostics and user selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCaptureDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub state: CaptureDeviceState,
}

/// Device selection policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioDeviceSelection {
    Default,
    Id(String),
    Name(String),
}

impl FromStr for AudioDeviceSelection {
    type Err = VoiceError;

    fn from_str(value: &str) -> Result<Self> {
        if value.trim().eq_ignore_ascii_case("default") {
            return Ok(Self::Default);
        }
        if value.trim().is_empty() {
            return Err(VoiceError::Config(
                "audio device selection must be one of: default, id:<device-id>, name:<device-name>"
                    .to_string(),
            ));
        }
        if let Some(id) = value.strip_prefix("id:") {
            if id.trim().is_empty() {
                return Err(VoiceError::Config(
                    "audio device selection id:<device-id> must include a non-empty device id"
                        .to_string(),
                ));
            }
            return Ok(Self::Id(id.to_string()));
        }
        if let Some(name) = value.strip_prefix("name:") {
            if name.trim().is_empty() {
                return Err(VoiceError::Config(
                    "audio device selection name:<device-name> must include a non-empty device name"
                        .to_string(),
                ));
            }
            return Ok(Self::Name(name.to_string()));
        }
        Err(VoiceError::Config(format!(
            "unsupported audio device selection {value:?}; expected default, id:<device-id>, or name:<device-name>"
        )))
    }
}

impl fmt::Display for AudioDeviceSelection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => formatter.write_str("default"),
            Self::Id(id) => write!(formatter, "id:{id}"),
            Self::Name(name) => write!(formatter, "name:{name}"),
        }
    }
}

/// Capture backend boundary used by tests and UI/CLI selection code.
pub trait AudioCaptureBackend: Send + Sync {
    fn list_input_devices(&self) -> Result<Vec<AudioCaptureDevice>>;
    fn capture_wav(
        &self,
        selection: &AudioDeviceSelection,
        max_duration: Duration,
    ) -> Result<AudioInput>;
}

/// Fake capture backend for unavailable, no-permission, and hotplug tests.
#[derive(Debug, Clone)]
pub struct FakeAudioCaptureBackend {
    inner: Arc<Mutex<FakeCaptureState>>,
}

#[derive(Debug, Clone)]
struct FakeCaptureState {
    devices: Vec<AudioCaptureDevice>,
    wav: Vec<u8>,
}

impl FakeAudioCaptureBackend {
    pub fn new(devices: Vec<AudioCaptureDevice>, wav: Vec<u8>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeCaptureState { devices, wav })),
        }
    }

    pub fn with_default_device(wav: Vec<u8>) -> Self {
        Self::new(
            vec![AudioCaptureDevice {
                id: "fixture-mic".to_string(),
                name: "Fixture microphone".to_string(),
                is_default: true,
                state: CaptureDeviceState::Available,
            }],
            wav,
        )
    }

    pub fn set_devices(&self, devices: Vec<AudioCaptureDevice>) {
        self.inner.lock().expect("fake capture lock").devices = devices;
    }
}

impl AudioCaptureBackend for FakeAudioCaptureBackend {
    fn list_input_devices(&self) -> Result<Vec<AudioCaptureDevice>> {
        Ok(self.inner.lock().expect("fake capture lock").devices.clone())
    }

    fn capture_wav(
        &self,
        selection: &AudioDeviceSelection,
        _max_duration: Duration,
    ) -> Result<AudioInput> {
        let state = self.inner.lock().expect("fake capture lock");
        let device = select_device(&state.devices, selection)?;
        match device.state {
            CaptureDeviceState::Available => Ok(AudioInput::wav(state.wav.clone())),
            CaptureDeviceState::Unavailable => Err(VoiceError::Recording(format!(
                "input device unavailable: {} ({})",
                device.name, device.id
            ))),
            CaptureDeviceState::PermissionDenied => Err(VoiceError::Recording(format!(
                "permission denied for input device: {} ({})",
                device.name, device.id
            ))),
        }
    }
}

/// Platform diagnostic result for capture device discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformAudioDiagnostic {
    pub platform: String,
    /// Kept for wire compatibility with early diagnostic reports. Real device
    /// enumeration now runs whenever this diagnostic is requested.
    pub opt_in: bool,
    pub available: bool,
    pub devices: Vec<AudioCaptureDevice>,
    pub reason: Option<String>,
}

/// Run a real-device diagnostic and return structured availability details.
pub fn run_platform_audio_diagnostic() -> PlatformAudioDiagnostic {
    let platform = std::env::consts::OS.to_string();
    match list_cpal_input_devices_bounded(CPAL_DEVICE_ENUMERATION_TIMEOUT) {
        Ok(devices) => PlatformAudioDiagnostic {
            available: devices.iter().any(|device| device.state == CaptureDeviceState::Available),
            devices,
            platform,
            opt_in: true,
            reason: None,
        },
        Err(err) => PlatformAudioDiagnostic {
            platform,
            opt_in: true,
            available: false,
            devices: Vec::new(),
            reason: Some(err.to_string()),
        },
    }
}

fn select_device<'a>(
    devices: &'a [AudioCaptureDevice],
    selection: &AudioDeviceSelection,
) -> Result<&'a AudioCaptureDevice> {
    let device = match selection {
        AudioDeviceSelection::Default => devices.iter().find(|device| device.is_default),
        AudioDeviceSelection::Id(id) => devices.iter().find(|device| device.id == *id),
        AudioDeviceSelection::Name(name) => devices.iter().find(|device| device.name == *name),
    };
    device.ok_or_else(|| {
        VoiceError::Recording(format!(
            "input device selection is no longer available: {selection:?}"
        ))
    })
}

fn list_cpal_input_devices() -> Result<Vec<AudioCaptureDevice>> {
    use cpal::traits::{DeviceTrait, HostTrait};

    let host = cpal::default_host();
    let default_id = host
        .default_input_device()
        .and_then(|device| device.id().ok())
        .map(|id| id.to_string());
    let mut devices = Vec::new();
    let input_devices = host.input_devices().map_err(|err| {
        VoiceError::Recording(format!("failed to enumerate input devices: {err}"))
    })?;
    for (index, device) in input_devices.enumerate() {
        let description = device.description().ok();
        let name = description
            .as_ref()
            .map(|description| description.name().to_string())
            .unwrap_or_else(|| format!("Unnamed input device {index}"));
        let id = device
            .id()
            .map(|id| id.to_string())
            .unwrap_or_else(|_| format!("cpal-input-{index}"));
        devices.push(listed_input_device(index, default_id.as_deref(), id, name));
    }
    Ok(devices)
}

fn list_cpal_input_devices_bounded(timeout: Duration) -> Result<Vec<AudioCaptureDevice>> {
    list_input_devices_with_timeout(timeout, list_cpal_input_devices)
}

fn list_input_devices_with_timeout<F>(
    timeout: Duration,
    enumerate: F,
) -> Result<Vec<AudioCaptureDevice>>
where
    F: FnOnce() -> Result<Vec<AudioCaptureDevice>> + Send + 'static,
{
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("ah-voice-cpal-device-enumeration".to_string())
        .spawn(move || {
            let _ = sender.send(enumerate());
        })
        .map_err(|err| {
            VoiceError::Recording(format!(
                "failed to start platform audio device enumeration: {err}"
            ))
        })?;

    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(VoiceError::Recording(format!(
            "timed out after {}ms enumerating platform audio input devices",
            timeout.as_millis()
        ))),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(VoiceError::Recording(
            "platform audio device enumeration worker exited without a result".to_string(),
        )),
    }
}

fn listed_input_device(
    _index: usize,
    default_id: Option<&str>,
    id: String,
    name: String,
) -> AudioCaptureDevice {
    AudioCaptureDevice {
        is_default: default_id == Some(id.as_str()),
        id,
        name,
        // Device enumeration is the diagnostic. Probing stream configs here can
        // block on CoreAudio/TCC/device drivers under full-suite load; actual
        // capture still validates `default_input_config` before recording.
        state: CaptureDeviceState::Available,
    }
}

impl AudioCaptureBackend for AudioRecorder {
    fn list_input_devices(&self) -> Result<Vec<AudioCaptureDevice>> {
        list_cpal_input_devices_bounded(CPAL_DEVICE_ENUMERATION_TIMEOUT)
    }

    fn capture_wav(
        &self,
        selection: &AudioDeviceSelection,
        max_duration: Duration,
    ) -> Result<AudioInput> {
        let device = selected_cpal_input_device(selection)?;
        Ok(AudioInput::wav(self.record_cpal_device_until_stopped(
            device,
            max_duration,
            || false,
        )?))
    }
}

pub(crate) fn selected_cpal_input_device(selection: &AudioDeviceSelection) -> Result<cpal::Device> {
    use cpal::traits::{DeviceTrait, HostTrait};

    let host = cpal::default_host();
    match selection {
        AudioDeviceSelection::Default => host
            .default_input_device()
            .ok_or_else(|| VoiceError::Recording("No input device available".to_string())),
        AudioDeviceSelection::Id(id) => {
            let devices = host.input_devices().map_err(|err| {
                VoiceError::Recording(format!("failed to enumerate input devices: {err}"))
            })?;
            for (index, device) in devices.enumerate() {
                let device_id = device
                    .id()
                    .map(|id| id.to_string())
                    .unwrap_or_else(|_| format!("cpal-input-{index}"));
                if device_id == *id {
                    return Ok(device);
                }
            }
            Err(VoiceError::Recording(format!(
                "input device selection is no longer available: {selection:?}"
            )))
        }
        AudioDeviceSelection::Name(name) => {
            let devices = host.input_devices().map_err(|err| {
                VoiceError::Recording(format!("failed to enumerate input devices: {err}"))
            })?;
            for (index, device) in devices.enumerate() {
                let description = device.description().ok();
                let device_name = description
                    .as_ref()
                    .map(|description| description.name().to_string())
                    .unwrap_or_else(|| format!("Unnamed input device {index}"));
                if device_name == *name {
                    return Ok(device);
                }
            }
            Err(VoiceError::Recording(format!(
                "input device selection is no longer available: {selection:?}"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_device_selection_parses_supported_forms() {
        assert_eq!(
            "default".parse::<AudioDeviceSelection>().expect("default"),
            AudioDeviceSelection::Default
        );
        assert_eq!(
            "DEFAULT".parse::<AudioDeviceSelection>().expect("DEFAULT"),
            AudioDeviceSelection::Default
        );
        assert_eq!(
            "id:alsa_input.usb-123".parse::<AudioDeviceSelection>().expect("id"),
            AudioDeviceSelection::Id("alsa_input.usb-123".to_string())
        );
        assert_eq!(
            "name:Studio Microphone".parse::<AudioDeviceSelection>().expect("name"),
            AudioDeviceSelection::Name("Studio Microphone".to_string())
        );
    }

    #[test]
    fn audio_device_selection_rejects_empty_and_unknown_forms() {
        for value in [
            "",
            "   ",
            "alsa_input.usb-123",
            "id:",
            "id:   ",
            "name:",
            "name:   ",
            "path:/dev/snd/0",
        ] {
            let err = value
                .parse::<AudioDeviceSelection>()
                .expect_err("invalid selection must be rejected");
            assert!(
                err.to_string().contains("audio device selection")
                    || err.to_string().contains("unsupported audio device selection"),
                "{value:?} produced {err}"
            );
        }
    }

    #[test]
    fn audio_device_selection_display_roundtrips_contract_forms() {
        for selection in [
            AudioDeviceSelection::Default,
            AudioDeviceSelection::Id("fixture-id".to_string()),
            AudioDeviceSelection::Id(" fixture-id ".to_string()),
            AudioDeviceSelection::Name("Fixture microphone".to_string()),
            AudioDeviceSelection::Name(" Fixture microphone ".to_string()),
        ] {
            let rendered = selection.to_string();
            assert_eq!(
                rendered.parse::<AudioDeviceSelection>().expect("roundtrip"),
                selection
            );
        }
    }

    #[test]
    fn listed_input_device_does_not_probe_capture_configuration() {
        let device = listed_input_device(
            0,
            Some("fixture-device"),
            "fixture-device".to_string(),
            "Fixture microphone".to_string(),
        );

        assert_eq!(
            device,
            AudioCaptureDevice {
                id: "fixture-device".to_string(),
                name: "Fixture microphone".to_string(),
                is_default: true,
                state: CaptureDeviceState::Available,
            }
        );
    }

    #[test]
    fn input_device_enumeration_timeout_returns_structured_error() {
        let started = std::time::Instant::now();
        let err = list_input_devices_with_timeout(Duration::from_millis(5), || {
            std::thread::sleep(Duration::from_millis(100));
            Ok(Vec::new())
        })
        .expect_err("slow platform enumeration must time out");

        assert!(
            started.elapsed() < Duration::from_secs(1),
            "device enumeration timeout must bound diagnostic latency"
        );
        assert!(
            err.to_string().contains("timed out"),
            "unexpected timeout error: {err}"
        );
    }

    #[test]
    fn input_device_enumeration_timeout_returns_worker_result() {
        let devices = list_input_devices_with_timeout(Duration::from_secs(1), || {
            Ok(vec![listed_input_device(
                0,
                Some("fixture-device"),
                "fixture-device".to_string(),
                "Fixture microphone".to_string(),
            )])
        })
        .expect("fast platform enumeration should return devices");

        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, "fixture-device");
        assert!(devices[0].is_default);
    }
}
