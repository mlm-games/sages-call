//! Native media device enumeration for the call settings UI.
//!
//! Audio comes from cpal's host; cameras come from Linux's video4linux sysfs
//! names, which needs no extra native dependency. Both fall back to a single
//! "Default" entry when the host exposes nothing (headless CI, WASM).

use miniter_audio::playback::{AudioDevice, input_devices, output_devices};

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

fn media_devices(kind: DeviceKind, list: Vec<AudioDevice>) -> Vec<MediaDevice> {
    if list.is_empty() {
        return vec![MediaDevice::default(kind)];
    }
    list.into_iter()
        .map(|device| MediaDevice {
            id: device.id,
            name: device.name,
            kind: kind.clone(),
        })
        .collect()
}

pub fn microphones() -> Vec<MediaDevice> {
    media_devices(DeviceKind::Microphone, input_devices().unwrap_or_default())
}

pub fn speakers() -> Vec<MediaDevice> {
    media_devices(DeviceKind::Speaker, output_devices().unwrap_or_default())
}

pub fn cameras() -> Vec<MediaDevice> {
    let mut devices = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("video")
                || name.len() == 5
                || !name[5..].chars().all(|c| c.is_ascii_digit())
            {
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
    devices.sort_by_key(|device| {
        device
            .id
            .trim_start_matches("/dev/video")
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });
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
