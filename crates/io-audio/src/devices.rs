//! cpal helpers — list input devices and expose them to the Tauri frontend.

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::SampleRate;
use serde::Serialize;
use std::fs::OpenOptions;
use std::io::Write;

const TARGET_RATE: u32 = 48_000;

fn log_path() -> std::path::PathBuf {
    std::env::temp_dir().join("nbfm-audio.log")
}

fn log(msg: &str) {
    eprintln!("{msg}");
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
    {
        let _ = writeln!(f, "{msg}");
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    pub name: String,
    pub friendly_name: String,
    pub default_sample_rate: u32,
    pub min_sample_rate: u32,
    pub max_sample_rate: u32,
    pub supports_48k: bool,
    pub is_default: bool,
    pub error: Option<String>,
}

/// Parse the text of `/proc/asound/cards` into (card number, ALSA card-id,
/// human description), e.g. (1, "CODEC", "USB Audio CODEC").
fn parse_alsa_cards(text: &str) -> Vec<(u32, String, String)> {
    let mut cards = Vec::new();
    // Line format: " 0 [CODEC          ]: USB-Audio - USB Audio CODEC"
    for line in text.lines() {
        let Some(open) = line.find('[') else { continue };
        let Ok(index) = line[..open].trim().parse::<u32>() else {
            continue;
        };
        let Some(close) = line[open..].find(']') else {
            continue;
        };
        let card_id = line[open + 1..open + close].trim().to_string();
        let Some(dash) = line[open + close..].find(" - ") else {
            continue;
        };
        let desc = line[open + close + dash + 3..].trim().to_string();
        if !card_id.is_empty() && !desc.is_empty() {
            cards.push((index, card_id, desc));
        }
    }
    cards
}

fn alsa_cards() -> Vec<(u32, String, String)> {
    std::fs::read_to_string("/proc/asound/cards")
        .map(|text| parse_alsa_cards(&text))
        .unwrap_or_default()
}

/// Map ALSA card-id (e.g. "CODEC") to its human description.
fn alsa_card_descriptions() -> std::collections::HashMap<String, String> {
    alsa_cards()
        .into_iter()
        .map(|(_, id, desc)| (id, desc))
        .collect()
}

/// cpal lists only the PCMs it can open, so a card already in use (often by
/// this very program, or by the other V5 window) is left out and a saved
/// choice looks missing. Add the direct-hardware entry of every card that has
/// a PCM 0 in this direction and is not listed, marked busy.
#[cfg(target_os = "linux")]
fn add_busy_cards(out: &mut Vec<DeviceInfo>, capture: bool) {
    let cards = alsa_card_descriptions();
    for (index, id, _) in alsa_cards() {
        let name = format!("hw:CARD={id},DEV=0");
        let pcm = format!(
            "/proc/asound/card{index}/pcm0{}",
            if capture { 'c' } else { 'p' }
        );
        if out.iter().any(|d| d.name == name) || !std::path::Path::new(&pcm).exists() {
            continue;
        }
        let friendly_name = friendly(&name, &cards);
        out.push(DeviceInfo {
            name,
            friendly_name,
            default_sample_rate: 0,
            min_sample_rate: 0,
            max_sample_rate: 0,
            supports_48k: false,
            is_default: false,
            error: Some("busy".into()),
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn add_busy_cards(_out: &mut [DeviceInfo], _capture: bool) {}

fn friendly(name: &str, cards: &std::collections::HashMap<String, String>) -> String {
    // Direct-hardware PCMs (`hw:CARD=…,DEV=0`) are the ones the ALSA-direct
    // backend opens untouched — tag them so the combo makes the difference
    // obvious. The virtual aliases below route through the sound server
    // (PulseAudio/PipeWire/dmix), which can resample and which the
    // ALSA-direct backend refuses unless the operator opted into the cpal
    // fallback (`audio_sound_server_fallback`); flag them as such.
    if let Some(rest) = name.strip_prefix("hw:CARD=") {
        let card_id = rest.split(',').next().unwrap_or(rest);
        if let Some(desc) = cards.get(card_id) {
            return format!("{desc} ({card_id}) · ALSA direct (hw:)");
        }
    }
    match name {
        "default" => "Système (default ALSA) · via serveur son".into(),
        "pulse" => "PulseAudio · via serveur son".into(),
        "pipewire" => "PipeWire · via serveur son".into(),
        _ => name.to_string(),
    }
}

/// Keep only meaningful entries: one direct-hardware alias per ALSA card
/// (`hw:CARD=*,DEV=0`) plus the high-level `default`/`pulse`/`pipewire`
/// aliases. Drops `sysdefault`, `surround*`, `iec958`, `dsnoop`, `front`,
/// rate converters, etc., which would otherwise flood the dropdown.
/// On non-Linux hosts (WASAPI / CoreAudio), cpal already returns one clean
/// entry per device — no filtering needed.
#[cfg(target_os = "linux")]
fn keep_device(name: &str) -> bool {
    matches!(name, "default" | "pulse" | "pipewire")
        || (name.starts_with("hw:CARD=") && name.ends_with(",DEV=0"))
}

#[cfg(not(target_os = "linux"))]
fn keep_device(_name: &str) -> bool {
    true
}

pub fn list_input_devices() -> Result<Vec<DeviceInfo>, Box<dyn std::error::Error>> {
    let _ = std::fs::remove_file(log_path());
    let host = cpal::default_host();
    log(&format!("[audio] host = {:?}", host.id()));
    let default_name = host.default_input_device().and_then(|d| d.name().ok());
    log(&format!("[audio] default input device = {default_name:?}"));

    let cards = alsa_card_descriptions();
    let mut out = Vec::new();
    for device in host.input_devices()? {
        let name = match device.name() {
            Ok(n) => n,
            Err(e) => {
                log(&format!("[audio] device.name() failed: {e}"));
                continue;
            }
        };
        if !keep_device(&name) {
            log(&format!("[audio] skip {name}"));
            continue;
        }
        let is_default = default_name.as_deref() == Some(name.as_str());
        let default_sample_rate = device
            .default_input_config()
            .map(|c| c.sample_rate().0)
            .unwrap_or(0);

        let (min_sample_rate, max_sample_rate, supports_48k, error) =
            match device.supported_input_configs() {
                Ok(iter) => {
                    let mut min = u32::MAX;
                    let mut max = 0u32;
                    let mut has_48k = false;
                    for cfg in iter {
                        let lo = cfg.min_sample_rate().0;
                        let hi = cfg.max_sample_rate().0;
                        if lo < min {
                            min = lo;
                        }
                        if hi > max {
                            max = hi;
                        }
                        if (lo..=hi).contains(&TARGET_RATE) {
                            has_48k = true;
                        }
                    }
                    if max == 0 {
                        (0, 0, false, Some("no supported config".into()))
                    } else {
                        (min, max, has_48k, None)
                    }
                }
                Err(e) => (0, 0, false, Some(e.to_string())),
            };

        log(&format!(
            "[audio] {name} default={default_sample_rate} range={min_sample_rate}-{max_sample_rate} 48k={supports_48k} default_dev={is_default} err={error:?}"
        ));

        let friendly_name = friendly(&name, &cards);
        out.push(DeviceInfo {
            name,
            friendly_name,
            default_sample_rate,
            min_sample_rate,
            max_sample_rate,
            supports_48k,
            is_default,
            error,
        });
    }
    add_busy_cards(&mut out, true);
    Ok(out)
}

pub fn list_output_devices() -> Result<Vec<DeviceInfo>, Box<dyn std::error::Error>> {
    let host = cpal::default_host();
    let default_name = host.default_output_device().and_then(|d| d.name().ok());
    let cards = alsa_card_descriptions();
    let mut out = Vec::new();
    for device in host.output_devices()? {
        let name = match device.name() {
            Ok(n) => n,
            Err(_) => continue,
        };
        if !keep_device(&name) {
            continue;
        }
        let is_default = default_name.as_deref() == Some(name.as_str());
        let default_sample_rate = device
            .default_output_config()
            .map(|c| c.sample_rate().0)
            .unwrap_or(0);
        let (min_sample_rate, max_sample_rate, supports_48k, error) =
            match device.supported_output_configs() {
                Ok(iter) => {
                    let mut min = u32::MAX;
                    let mut max = 0u32;
                    let mut has_48k = false;
                    for cfg in iter {
                        let lo = cfg.min_sample_rate().0;
                        let hi = cfg.max_sample_rate().0;
                        if lo < min {
                            min = lo;
                        }
                        if hi > max {
                            max = hi;
                        }
                        if (lo..=hi).contains(&TARGET_RATE) {
                            has_48k = true;
                        }
                    }
                    if max == 0 {
                        (0, 0, false, Some("no supported config".into()))
                    } else {
                        (min, max, has_48k, None)
                    }
                }
                Err(e) => (0, 0, false, Some(e.to_string())),
            };
        let friendly_name = friendly(&name, &cards);
        out.push(DeviceInfo {
            name,
            friendly_name,
            default_sample_rate,
            min_sample_rate,
            max_sample_rate,
            supports_48k,
            is_default,
            error,
        });
    }
    add_busy_cards(&mut out, false);
    Ok(out)
}

/// Verify that a named device can be opened at 48 kHz; returns the actual
/// sample-rate that will be used (target if accepted, else device default).
#[allow(dead_code)]
pub fn check_device_48k(name: &str) -> Result<u32, Box<dyn std::error::Error>> {
    let host = cpal::default_host();
    let device = host
        .input_devices()?
        .find(|d| d.name().map(|n| n == name).unwrap_or(false))
        .ok_or("device not found")?;
    for cfg in device.supported_input_configs()? {
        if cfg.min_sample_rate().0 <= TARGET_RATE && TARGET_RATE <= cfg.max_sample_rate().0 {
            let _ = cfg.with_sample_rate(SampleRate(TARGET_RATE));
            return Ok(TARGET_RATE);
        }
    }
    Ok(device.default_input_config()?.sample_rate().0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alsa_cards_are_parsed() {
        let text = " 0 [PCH            ]: HDA-Intel - HDA Intel PCH\n                      HDA Intel PCH at 0x6002130000 irq 176\n 1 [Device         ]: USB-Audio - USB Audio Device\n                      C-Media Electronics Inc. USB Audio Device\n";
        assert_eq!(
            parse_alsa_cards(text),
            vec![
                (0, "PCH".to_string(), "HDA Intel PCH".to_string()),
                (1, "Device".to_string(), "USB Audio Device".to_string()),
            ]
        );
    }

    #[test]
    fn busy_card_is_named_like_a_free_one() {
        let cards = [("Device".to_string(), "USB Audio Device".to_string())].into();
        assert_eq!(
            friendly("hw:CARD=Device,DEV=0", &cards),
            "USB Audio Device (Device) · ALSA direct (hw:)"
        );
    }
}
