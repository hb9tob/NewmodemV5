//! Registry of the SDR backends of this GUI: the only place that names
//! every backend. `sdr-core` declares the trait, the backend crates
//! implement it, this shim lists them; adding a backend is one line here.

use std::sync::Arc;

use sdr_core::{DeviceDescriptor, SdrBackend, SdrConfig, SdrDevice, SdrError};

use crate::qo100_band::TxUse;

/// Build the static list of SDR backends compiled into this binary.
///
/// Order is the order the GUI surfaces them in the device dropdown
/// (after the "Sound card" group): Pluto, SDRplay, RTL-SDR.
pub fn registered_backends() -> Vec<Arc<dyn SdrBackend>> {
    vec![
        Arc::new(sdr_pluto::backend::PlutoBackend),
        #[cfg(feature = "sdrplay")]
        Arc::new(sdr_sdrplay::backend::SdrplayBackend),
        Arc::new(sdr_rtlsdr::backend::RtlsdrBackend),
    ]
}

/// Look up a backend by ID. Returns
/// [`SdrError::UnknownBackend`] when the registered set doesn't
/// contain it (a settings.json from another build).
pub fn backend_by_id(id: &str) -> Result<Arc<dyn SdrBackend>, SdrError> {
    registered_backends()
        .into_iter()
        .find(|b| b.id() == id)
        .ok_or_else(|| SdrError::UnknownBackend(id.to_string()))
}

/// Devices of `backend` to offer. The Plutos of the settings come first,
/// reachable or not; the network is searched only if the operator left the
/// automatic discovery on.
pub fn list_devices(
    backend: &dyn SdrBackend,
    cfg: &crate::settings::SdrSettings,
) -> Result<Vec<DeviceDescriptor>, SdrError> {
    if backend.id() != sdr_pluto::backend::BACKEND_ID {
        return backend.list_devices();
    }
    let mut devices: Vec<DeviceDescriptor> = cfg
        .plutos
        .devices
        .iter()
        .map(|p| DeviceDescriptor::new(sdr_pluto::backend::BACKEND_ID, p.uri.as_str(), p.label()))
        .collect();
    if cfg.plutos.auto_discovery {
        for found in backend.list_devices()? {
            if devices.iter().all(|d| d.id != found.id) {
                devices.push(found);
            }
        }
    }
    Ok(devices)
}

/// Parse a composite device name `"<backend_id>:<device_id>"` back
/// into (backend handle, device-id slice). Returns `None` when the
/// name doesn't match the `<registered_id>:…` shape — the caller
/// then treats it as a sound-card name.
pub fn parse_composite_name(name: &str) -> Option<(Arc<dyn SdrBackend>, &str)> {
    let (backend_id, device_id) = name.split_once(':')?;
    backend_by_id(backend_id).ok().map(|b| (b, device_id))
}

/// An opened SDR and the settings it was opened with.
pub type OpenedSdr = (Box<dyn SdrDevice>, SdrConfig);

/// Open the SDR named `device_name` with its settings, which are returned
/// too; `None` for a sound card.
pub fn open_tx_device(
    device_name: &str,
    cfg: &crate::settings::Settings,
) -> Option<Result<OpenedSdr, String>> {
    let (backend, device_id) = parse_composite_name(device_name)?;
    let sdr_cfg = cfg.sdr_config_for(backend.id(), device_id);
    let descriptor = sdr_core::DeviceDescriptor::new(
        backend.id(),
        device_id,
        format!("{}:{device_id}", backend.id()),
    );
    let device = crate::app_log::step("tx", &format!("opening SDR {device_name}"), || {
        backend
            .open(&descriptor, &sdr_cfg)
            .map_err(|e| format!("{}: {e}", backend.id()))
    });
    Some(device.map(|d| (d, sdr_cfg)))
}

/// Resolve `device_name` to a TX `SampleSink`. A composite SDR name
/// (`<backend>:<device_id>`) opens the device and asks for its `tx_sink()`;
/// any other name is a sound card, played through the persisted audio
/// backend. An RX-only SDR is a clean error so the operator picks another
/// TX device. A QO-100 station outside the segments open to the modem is
/// refused before anything opens (qo100_band).
pub fn resolve_tx_sink(
    device_name: &str,
    cfg: &crate::settings::Settings,
) -> Result<Arc<dyn io_audio::SampleSink>, String> {
    crate::qo100_band::check_station_tx(cfg, device_name, TxUse::Modem)?;
    if let Some(opened) = open_tx_device(device_name, cfg) {
        let (device, _) = opened?;
        device
            .tx_sink()
            .ok_or_else(|| format!("{} est RX uniquement", device.descriptor().backend_id))
    } else {
        crate::app_log::log(
            "tx",
            format!("sound card {device_name:?} ({})", cfg.audio_backend),
        );
        Ok(io_audio::make_sink(
            io_audio::AudioBackend::from_setting(&cfg.audio_backend),
            device_name,
            cfg.audio_sound_server_fallback,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{PlutoEntry, PlutoList, SdrSettings};

    struct OnePluto;

    impl SdrBackend for OnePluto {
        fn id(&self) -> &'static str {
            "pluto"
        }
        fn display_name(&self) -> &'static str {
            "test"
        }
        fn capabilities(&self) -> &sdr_core::BackendCapabilities {
            unimplemented!()
        }
        fn list_devices(&self) -> Result<Vec<DeviceDescriptor>, SdrError> {
            Ok(vec![DeviceDescriptor::new(
                "pluto",
                "ip:192.168.2.1",
                "found",
            )])
        }
        fn open(
            &self,
            _: &DeviceDescriptor,
            _: &SdrConfig,
        ) -> Result<Box<dyn SdrDevice>, SdrError> {
            unimplemented!()
        }
    }

    #[test]
    fn plutos_of_the_list_then_those_found() {
        let names = |auto_discovery, uris: &[&str]| -> Vec<String> {
            let cfg = SdrSettings {
                plutos: PlutoList {
                    auto_discovery,
                    devices: uris
                        .iter()
                        .map(|uri| PlutoEntry {
                            uri: uri.to_string(),
                            name: "Mine".into(),
                        })
                        .collect(),
                    levels: None,
                },
                ..SdrSettings::default()
            };
            let list = list_devices(&OnePluto, &cfg).unwrap();
            list.into_iter().map(|d| d.friendly_name).collect()
        };
        assert_eq!(names(true, &[]), ["found"]);
        assert!(names(false, &[]).is_empty());
        assert_eq!(names(false, &["ip:10.0.0.2"]), ["Mine (10.0.0.2)"]);
        assert_eq!(names(true, &["ip:10.0.0.2"]), ["Mine (10.0.0.2)", "found"]);
        assert_eq!(names(true, &["ip:192.168.2.1"]), ["Mine (192.168.2.1)"]);
    }
}
