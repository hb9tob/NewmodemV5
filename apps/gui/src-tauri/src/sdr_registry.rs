//! Registry of the SDR backends of this GUI: the only place that names
//! every backend. `sdr-core` declares the trait, the backend crates
//! implement it, this shim lists them; adding a backend is one line here.

use std::sync::Arc;

use sdr_core::{SdrBackend, SdrConfig, SdrDevice, SdrError};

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
