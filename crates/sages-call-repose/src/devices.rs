//! Native media device enumeration for the call settings UI.
//!
//! Audio comes from cpal's host; cameras come from Linux's video4linux sysfs
//! names, which needs no extra native dependency. Both fall back to a single
//! "Default" entry when the host exposes nothing (headless CI, WASM).

use cpal::traits::{DeviceTrait, HostTrait};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Microphone,
    Speaker,
    Camera,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaDevice {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
}

impl MediaDevice {
    pub fn default(kind: DeviceKind) -> Self {
        Self {
            id: "default".to_owned(),
            name: "Default".to_owned(),
            kind,
        }
    }
}

pub fn microphones() -> Vec<MediaDevice> {
    let host = cpal::default_host();
    let mut devices: Vec<MediaDevice> = host
        .input_devices()
        .into_iter()
        .flatten()
        .filter_map(|device| {
            let name = device.description().ok()?.name().to_owned();
            Some(MediaDevice {
                id: name.clone(),
                name,
                kind: DeviceKind::Microphone,
            })
        })
        .collect();
    if devices.is_empty() {
        devices.push(MediaDevice::default(DeviceKind::Microphone));
    }
    devices
}

pub fn speakers() -> Vec<MediaDevice> {
    let host = cpal::default_host();
    let mut devices: Vec<MediaDevice> = host
        .output_devices()
        .into_iter()
        .flatten()
        .filter_map(|device| {
            let name = device.description().ok()?.name().to_owned();
            Some(MediaDevice {
                id: name.clone(),
                name,
                kind: DeviceKind::Speaker,
            })
        })
        .collect();
    if devices.is_empty() {
        devices.push(MediaDevice::default(DeviceKind::Speaker));
    }
    devices
}

pub fn cameras() -> Vec<MediaDevice> {
    let mut devices = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("video") || !name[5..].chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let label = std::fs::read_to_string(format!("/sys/class/video4linux/{name}/name"))
                .map(|text| text.trim().to_owned())
                .unwrap_or_else(|_| format!("Camera ({name})"));
            devices.push(MediaDevice {
                id: format!("/dev/{name}"),
                name: label,
                kind: DeviceKind::Camera,
            });
        }
    }
    devices.sort_by(|a, b| a.id.cmp(&b.id));
    if devices.is_empty() {
        devices.push(MediaDevice::default(DeviceKind::Camera));
    }
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_enumeration_has_a_default_entry() {
        assert!(!microphones().is_empty());
        assert!(!speakers().is_empty());
        assert!(!cameras().is_empty());
    }

    #[test]
    fn devices_are_tagged_with_their_kind() {
        assert!(
            microphones()
                .iter()
                .all(|device| device.kind == DeviceKind::Microphone)
        );
        assert!(
            speakers()
                .iter()
                .all(|device| device.kind == DeviceKind::Speaker)
        );
        assert!(
            cameras()
                .iter()
                .all(|device| device.kind == DeviceKind::Camera)
        );
    }
}
