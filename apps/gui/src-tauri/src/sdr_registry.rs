//! Registry of the SDR backends of this GUI: the only place that names
//! every backend. `sdr-core` declares the trait, the backend crates
//! implement it, this shim lists them; adding a backend is one line here.

use std::sync::Arc;

use sdr_core::{SdrBackend, SdrError};

/// Build the static list of SDR backends compiled into this binary.
///
/// Order is the order the GUI surfaces them in the device dropdown
/// (after the "Sound card" group): Pluto, SDRplay, RTL-SDR.
pub fn registered_backends() -> Vec<Arc<dyn SdrBackend>> {
    vec![
        Arc::new(sdr_pluto::backend::PlutoBackend),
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
