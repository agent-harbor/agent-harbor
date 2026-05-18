// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capture device discovery, selection, and opt-in platform diagnostics.

use crate::backend::AudioInput;
use crate::recorder::AudioRecorder;
use crate::{Result, VoiceError};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// Opt-in platform diagnostic result. Default CI should not touch real devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformAudioDiagnostic {
    pub platform: String,
    pub opt_in: bool,
    pub available: bool,
    pub devices: Vec<AudioCaptureDevice>,
    pub reason: Option<String>,
}

/// Run a real-device diagnostic only when `AH_VOICE_REAL_DEVICE_DIAGNOSTIC=1`.
pub fn run_platform_audio_diagnostic() -> PlatformAudioDiagnostic {
    let platform = std::env::consts::OS.to_string();
    let opt_in = std::env::var("AH_VOICE_REAL_DEVICE_DIAGNOSTIC").ok().as_deref() == Some("1");
    if !opt_in {
        return PlatformAudioDiagnostic {
            platform,
            opt_in,
            available: false,
            devices: Vec::new(),
            reason: Some(
                "set AH_VOICE_REAL_DEVICE_DIAGNOSTIC=1 to query real capture devices".to_string(),
            ),
        };
    }

    match list_cpal_input_devices() {
        Ok(devices) => PlatformAudioDiagnostic {
            available: devices.iter().any(|device| device.state == CaptureDeviceState::Available),
            devices,
            platform,
            opt_in,
            reason: None,
        },
        Err(err) => PlatformAudioDiagnostic {
            platform,
            opt_in,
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
        let available = device.default_input_config().is_ok();
        devices.push(AudioCaptureDevice {
            is_default: default_id.as_deref() == Some(id.as_str()),
            id,
            name,
            state: if available {
                CaptureDeviceState::Available
            } else {
                CaptureDeviceState::Unavailable
            },
        });
    }
    Ok(devices)
}

impl AudioCaptureBackend for AudioRecorder {
    fn list_input_devices(&self) -> Result<Vec<AudioCaptureDevice>> {
        list_cpal_input_devices()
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

fn selected_cpal_input_device(selection: &AudioDeviceSelection) -> Result<cpal::Device> {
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
