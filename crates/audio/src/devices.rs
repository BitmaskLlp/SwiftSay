use std::collections::{HashMap, HashSet};

use crate::InputDevice;

pub(crate) fn normalize_devices(devices: Vec<InputDevice>) -> Vec<InputDevice> {
    let card_ids = alsa_card_ids();
    normalize_devices_with_card_map(devices, &card_ids)
}

#[derive(Debug)]
struct AlsaPcm {
    prefix: String,
    card: String,
    dev: String,
    symbolic_card: bool,
    unmapped_numeric: bool,
}

fn normalize_devices_with_card_map(
    devices: Vec<InputDevice>,
    card_ids: &HashMap<String, String>,
) -> Vec<InputDevice> {
    enum Entry {
        Passthrough(InputDevice),
        Alsa {
            device: InputDevice,
            pcm: AlsaPcm,
            rank: u8,
        },
    }

    let mut entries: Vec<Entry> = Vec::with_capacity(devices.len());
    let mut alsa_slots: HashMap<(String, String), usize> = HashMap::new();
    let mut seen_ids: HashSet<String> = HashSet::with_capacity(devices.len());

    for device in devices {
        if !seen_ids.insert(device.id.clone()) {
            continue;
        }
        let Some(pcm_id) = device.id.strip_prefix("alsa:") else {
            entries.push(Entry::Passthrough(device));
            continue;
        };

        let Some(parsed) = parse_alsa_pcm(pcm_id, card_ids) else {
            // Virtual/playback-only ALSA pseudo-device.
            continue;
        };

        match parsed {
            ParsedAlsa::Custom => entries.push(Entry::Passthrough(device)),
            ParsedAlsa::Hardware(pcm) => {
                let rank = alsa_prefix_rank(&pcm.prefix, pcm.symbolic_card);
                let key = (pcm.card.clone(), pcm.dev.clone());
                if let Some(&slot) = alsa_slots.get(&key) {
                    if let Entry::Alsa {
                        device: existing,
                        pcm: existing_pcm,
                        rank: existing_rank,
                    } = &mut entries[slot]
                    {
                        let is_default = existing.is_default || device.is_default;
                        if rank < *existing_rank {
                            *existing = device;
                            *existing_pcm = pcm;
                            *existing_rank = rank;
                        }
                        existing.is_default = is_default;
                    }
                } else {
                    let slot = entries.len();
                    alsa_slots.insert(key, slot);
                    entries.push(Entry::Alsa { device, pcm, rank });
                }
            }
        }
    }

    // Fallback when /sys/class/sound and /proc/asound cannot map numeric card indices:
    // drop an unmapped numeric hw/plughw entry if it has a unique 1-to-1 (name, dev)
    // match with a symbolic card hint.
    let drop_indices: HashSet<usize> = {
        let mut symbolic_counts: HashMap<(&str, &str), usize> = HashMap::new();
        let mut unmapped_counts: HashMap<(&str, &str), usize> = HashMap::new();
        for entry in &entries {
            if let Entry::Alsa { device, pcm, .. } = entry {
                let key = (device.name.as_str(), pcm.dev.as_str());
                if pcm.unmapped_numeric {
                    *unmapped_counts.entry(key).or_default() += 1;
                } else {
                    *symbolic_counts.entry(key).or_default() += 1;
                }
            }
        }
        entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let Entry::Alsa { device, pcm, .. } = entry else {
                    return None;
                };
                let key = (device.name.as_str(), pcm.dev.as_str());
                (pcm.unmapped_numeric
                    && symbolic_counts.get(&key) == Some(&1)
                    && unmapped_counts.get(&key) == Some(&1))
                .then_some(index)
            })
            .collect()
    };

    let mut result = Vec::with_capacity(entries.len());
    for (index, entry) in entries.into_iter().enumerate() {
        if drop_indices.contains(&index) {
            continue;
        }
        match entry {
            Entry::Passthrough(device) | Entry::Alsa { device, .. } => result.push(device),
        }
    }

    disambiguate_names(&mut result, card_ids);
    result
}

enum ParsedAlsa {
    Custom,
    Hardware(AlsaPcm),
}

fn parse_alsa_pcm(pcm_id: &str, card_ids: &HashMap<String, String>) -> Option<ParsedAlsa> {
    let Some((prefix, params)) = pcm_id.split_once(':') else {
        return (!is_ignored_alsa_bare(pcm_id)).then_some(ParsedAlsa::Custom);
    };

    if is_ignored_alsa_prefix(prefix) {
        return None;
    }

    let mut card: Option<&str> = None;
    let mut dev: Option<&str> = None;
    for (index, part) in params.split(',').enumerate() {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("CARD=") {
            card = Some(value);
        } else if let Some(value) = part.strip_prefix("DEV=") {
            dev = Some(value);
        } else if !part.contains('=') && !part.is_empty() {
            match index {
                0 if card.is_none() => card = Some(part),
                1 if dev.is_none() => dev = Some(part),
                _ => {}
            }
        }
    }

    let Some(raw_card) = card.filter(|value| !value.is_empty()) else {
        return Some(ParsedAlsa::Custom);
    };

    let is_numeric = raw_card.bytes().all(|byte| byte.is_ascii_digit());
    let (resolved_card, unmapped_numeric) = if is_numeric {
        match card_ids.get(raw_card) {
            Some(symbolic) => (symbolic.clone(), false),
            None => (raw_card.to_owned(), true),
        }
    } else {
        (raw_card.to_owned(), false)
    };

    Some(ParsedAlsa::Hardware(AlsaPcm {
        prefix: prefix.to_owned(),
        card: resolved_card,
        dev: dev
            .filter(|value| !value.is_empty())
            .unwrap_or("0")
            .to_owned(),
        symbolic_card: !is_numeric,
        unmapped_numeric,
    }))
}

fn is_ignored_alsa_bare(name: &str) -> bool {
    matches!(
        name,
        "null"
            | "default"
            | "sysdefault"
            | "pipewire"
            | "pulse"
            | "jack"
            | "oss"
            | "dmix"
            | "dsnoop"
            | "hw"
            | "plughw"
            | "front"
            | "rear"
            | "center_lfe"
            | "side"
            | "surround21"
            | "surround40"
            | "surround41"
            | "surround50"
            | "surround51"
            | "surround71"
            | "iec958"
            | "spdif"
            | "hdmi"
            | "a52"
            | "modem"
            | "phoneline"
            | "usbstream"
            | "upmix"
            | "vdownmix"
            | "speex"
            | "speexrate"
            | "samplerate"
            | "lavrate"
    )
}

fn is_ignored_alsa_prefix(prefix: &str) -> bool {
    matches!(
        prefix,
        "null"
            | "dmix"
            | "rear"
            | "center_lfe"
            | "side"
            | "surround21"
            | "surround40"
            | "surround41"
            | "surround50"
            | "surround51"
            | "surround71"
            | "hdmi"
            | "a52"
            | "usbstream"
            | "upmix"
            | "vdownmix"
    )
}

fn alsa_prefix_rank(prefix: &str, symbolic_card: bool) -> u8 {
    match (prefix, symbolic_card) {
        ("sysdefault", true) => 0,
        ("default", true) => 1,
        ("dsnoop", true) => 2,
        ("plughw", true) => 3,
        ("sysdefault", false) => 4,
        ("default", false) => 5,
        ("dsnoop", false) => 6,
        ("plughw", false) => 7,
        ("front", true) => 8,
        ("front", false) => 9,
        ("hw", true) => 10,
        ("hw", false) => 11,
        (_, true) => 12,
        (_, false) => 13,
    }
}

fn disambiguate_names(devices: &mut [InputDevice], card_ids: &HashMap<String, String>) {
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, device) in devices.iter().enumerate() {
        groups.entry(device.name.clone()).or_default().push(index);
    }

    for (base_name, indices) in groups {
        if indices.len() < 2 {
            continue;
        }

        let candidates: Vec<Option<String>> = indices
            .iter()
            .map(|&index| alsa_disambiguator(&devices[index].id, card_ids))
            .collect();

        let all_distinct = candidates.iter().all(Option::is_some)
            && candidates.iter().flatten().collect::<HashSet<_>>().len() == indices.len();

        if all_distinct {
            for (index, suffix) in indices.into_iter().zip(candidates.into_iter().flatten()) {
                devices[index].name = format!("{base_name} ({suffix})");
            }
        } else {
            for (offset, index) in indices.into_iter().enumerate() {
                devices[index].name = format!("{base_name} ({})", offset + 1);
            }
        }
    }
}

fn alsa_disambiguator(id: &str, card_ids: &HashMap<String, String>) -> Option<String> {
    let pcm_id = id.strip_prefix("alsa:")?;
    let ParsedAlsa::Hardware(pcm) = parse_alsa_pcm(pcm_id, card_ids)? else {
        return None;
    };
    Some(if pcm.dev == "0" {
        pcm.card
    } else {
        format!("{}, device {}", pcm.card, pcm.dev)
    })
}

#[cfg(target_os = "linux")]
fn alsa_card_ids() -> HashMap<String, String> {
    let mut map = HashMap::new();
    for root in ["/sys/class/sound", "/proc/asound"] {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let Some(index) = name.strip_prefix("card") else {
                continue;
            };
            if index.is_empty()
                || !index.bytes().all(|byte| byte.is_ascii_digit())
                || map.contains_key(index)
            {
                continue;
            }
            if let Ok(card_id) = std::fs::read_to_string(entry.path().join("id")) {
                let card_id = card_id.trim();
                if !card_id.is_empty() {
                    map.insert(index.to_owned(), card_id.to_owned());
                }
            }
        }
    }
    map
}

#[cfg(not(target_os = "linux"))]
fn alsa_card_ids() -> HashMap<String, String> {
    HashMap::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str) -> InputDevice {
        InputDevice {
            id: id.into(),
            name: name.into(),
            is_default: false,
        }
    }

    #[test]
    fn fedora_alsa_duplicates_and_virtual_devices_are_collapsed() {
        let card_ids = HashMap::from([
            ("0".into(), "Microphone".into()),
            ("3".into(), "Generic_1".into()),
        ]);
        let raw = vec![
            device(
                "alsa:null",
                "Discard all samples (playback) or generate zero samples (capture)",
            ),
            device("alsa:sysdefault", "Default Audio Device"),
            device("alsa:pipewire", "PipeWire Sound Server"),
            InputDevice {
                id: "alsa:default".into(),
                name: "Default ALSA Output (currently PipeWire Media Server)".into(),
                is_default: true,
            },
            device(
                "alsa:sysdefault:CARD=Microphone",
                "USB Condenser Microphone, USB Audio",
            ),
            device(
                "alsa:front:CARD=Microphone,DEV=0",
                "USB Condenser Microphone, USB Audio",
            ),
            device(
                "alsa:sysdefault:CARD=Generic_1",
                "HD-Audio Generic, ALC897 Analog",
            ),
            device(
                "alsa:front:CARD=Generic_1,DEV=0",
                "HD-Audio Generic, ALC897 Analog",
            ),
            device(
                "alsa:hw:CARD=0,DEV=0",
                "USB Condenser Microphone, USB Audio",
            ),
            device(
                "alsa:plughw:CARD=0,DEV=0",
                "USB Condenser Microphone, USB Audio",
            ),
            device("alsa:hw:CARD=3,DEV=0", "HD-Audio Generic, ALC897 Analog"),
            device(
                "alsa:plughw:CARD=3,DEV=0",
                "HD-Audio Generic, ALC897 Analog",
            ),
            device(
                "alsa:hw:CARD=3,DEV=2",
                "HD-Audio Generic, ALC897 Alt Analog",
            ),
            device(
                "alsa:plughw:CARD=3,DEV=2",
                "HD-Audio Generic, ALC897 Alt Analog",
            ),
        ];

        let normalized = normalize_devices_with_card_map(raw, &card_ids);
        assert_eq!(
            normalized,
            vec![
                device(
                    "alsa:sysdefault:CARD=Microphone",
                    "USB Condenser Microphone, USB Audio",
                ),
                device(
                    "alsa:sysdefault:CARD=Generic_1",
                    "HD-Audio Generic, ALC897 Analog",
                ),
                device(
                    "alsa:plughw:CARD=3,DEV=2",
                    "HD-Audio Generic, ALC897 Alt Analog",
                ),
            ]
        );
    }

    #[test]
    fn identical_dual_usb_microphones_are_preserved_and_disambiguated() {
        let card_ids = HashMap::from([
            ("0".into(), "Microphone".into()),
            ("1".into(), "Microphone_1".into()),
        ]);
        let raw = vec![
            device(
                "alsa:sysdefault:CARD=Microphone",
                "USB Condenser Microphone, USB Audio",
            ),
            device(
                "alsa:plughw:CARD=0,DEV=0",
                "USB Condenser Microphone, USB Audio",
            ),
            device(
                "alsa:sysdefault:CARD=Microphone_1",
                "USB Condenser Microphone, USB Audio",
            ),
            device(
                "alsa:plughw:CARD=1,DEV=0",
                "USB Condenser Microphone, USB Audio",
            ),
        ];

        let normalized = normalize_devices_with_card_map(raw, &card_ids);
        assert_eq!(
            normalized,
            vec![
                device(
                    "alsa:sysdefault:CARD=Microphone",
                    "USB Condenser Microphone, USB Audio (Microphone)",
                ),
                device(
                    "alsa:sysdefault:CARD=Microphone_1",
                    "USB Condenser Microphone, USB Audio (Microphone_1)",
                ),
            ]
        );
    }

    #[test]
    fn fallback_deduplicates_unmapped_numeric_cards_on_single_match() {
        let raw = vec![
            device(
                "alsa:sysdefault:CARD=Microphone",
                "USB Condenser Microphone, USB Audio",
            ),
            device(
                "alsa:hw:CARD=0,DEV=0",
                "USB Condenser Microphone, USB Audio",
            ),
            device(
                "alsa:plughw:CARD=0,DEV=0",
                "USB Condenser Microphone, USB Audio",
            ),
        ];

        let normalized = normalize_devices_with_card_map(raw, &HashMap::new());
        assert_eq!(
            normalized,
            vec![device(
                "alsa:sysdefault:CARD=Microphone",
                "USB Condenser Microphone, USB Audio",
            )]
        );
    }

    #[test]
    fn custom_alsa_pcm_and_non_alsa_devices_are_preserved() {
        let raw = vec![
            device("alsa:studio_mic", "Studio Microphone"),
            device("alsa:dmix:CARD=Generic,DEV=0", "Should Be Filtered"),
            device("wasapi:dev-1", "USB Mic"),
            device("wasapi:dev-2", "USB Mic"),
        ];

        let normalized = normalize_devices_with_card_map(raw, &HashMap::new());
        assert_eq!(
            normalized,
            vec![
                device("alsa:studio_mic", "Studio Microphone"),
                device("wasapi:dev-1", "USB Mic (1)"),
                device("wasapi:dev-2", "USB Mic (2)"),
            ]
        );
    }
}
