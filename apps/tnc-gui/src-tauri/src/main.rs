#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Window of `v5-tnc`: settings, state of the link, constellation.
//!
//! One window is one radio. The argument is the name of the station
//! (`station` by default), whose settings are in the user's configuration
//! directory, or the path of a `.toml` file.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use io_audio::devices::{self, DeviceInfo};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};
use v5_arq::frame::Reason;
use v5_arq::station::{Doing, End, Status, LEVEL_RANGE_DBFS, LEVEL_WARNING_DBFS};
use v5_tnc::config::Settings;
use v5_tnc::{Handle, Tnc, Update};
use v5_worker::LinkEvent;
use v5_worker_base::ptt;

/// How long the PTT test keys the radio.
const PTT_TEST: Duration = Duration::from_secs(1);

struct Running {
    handle: Handle,
    thread: JoinHandle<()>,
}

struct App {
    /// File of the settings.
    path: PathBuf,
    running: Mutex<Option<Running>>,
    /// Last state told, for a page that opens later.
    status: Mutex<Value>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl App {
    fn in_session(&self) -> bool {
        lock(&self.running).is_some() && !lock(&self.status)["peer"].is_null()
    }

    /// Refused while a session is up. The message is a key of the page.
    fn check_idle(&self) -> Result<(), String> {
        if self.in_session() {
            return Err("err.in_session".into());
        }
        Ok(())
    }

    /// Settings of the file, or empty ones if there is none yet.
    fn settings(&self) -> Result<Settings, String> {
        if self.path.exists() {
            return Settings::read(&self.path);
        }
        let mut s = Settings::parse("input = ''\noutput = ''")?;
        s.log = Some(self.path.with_extension("log"));
        Ok(s)
    }

    fn start(&self, app: &AppHandle) -> Result<(), String> {
        let mut running = lock(&self.running);
        if running.as_ref().is_some_and(|r| !r.thread.is_finished()) {
            return Ok(());
        }
        let settings = self.settings()?;
        if settings.input.is_empty() || settings.output.is_empty() {
            return Err("err.no_cards".into());
        }
        let (tnc, handle) = Tnc::new(settings, &self.path, None);
        let app = app.clone();
        let thread = std::thread::spawn(move || {
            let result = tnc.run(|u| tell(&app, &u));
            *lock(&app.state::<App>().status) = Value::Null;
            send(&app, json!({ "kind": "stopped", "error": result.err() }));
        });
        *running = Some(Running { handle, thread });
        Ok(())
    }

    /// Returns once the transmitter is off. `true` if it was running.
    fn stop(&self) -> bool {
        let Some(r) = lock(&self.running).take() else {
            return false;
        };
        let was = !r.thread.is_finished();
        r.handle.stop();
        let _ = r.thread.join();
        was
    }
}

fn send(app: &AppHandle, v: Value) {
    let _ = app.emit("update", v);
}

fn tell(app: &AppHandle, u: &Update) {
    let v = match u {
        Update::Ready => json!({ "kind": "ready" }),
        Update::Log(line) => json!({ "kind": "log", "line": line }),
        Update::Host(on) => json!({ "kind": "host", "on": on }),
        Update::Link(e) => match e {
            LinkEvent::Status(s) => {
                let v = status(s);
                *lock(&app.state::<App>().status) = v.clone();
                v
            }
            LinkEvent::Scope(s) => json!({
                "kind": "scope",
                "profile": s.profile.map(|p| p.name),
                "mer_db": s.mer_db,
                "symbols": s.symbols,
            }),
            LinkEvent::Progress(p) => json!({
                "kind": "progress",
                "confirmed": p.confirmed,
                "sent": p.sent,
                "to_send": p.to_send,
                "received": p.received,
                "to_receive": p.to_receive,
                "more": p.more,
            }),
            LinkEvent::Busy(on) => json!({ "kind": "busy", "on": on }),
            LinkEvent::InputPeak(p) => json!({ "kind": "peak", "peak": p }),
            LinkEvent::Ended(e) => json!({ "kind": "ended", "why": ended(e) }),
            _ => return,
        },
    };
    send(app, v);
}

fn status(s: &Status) -> Value {
    let mode = |m: Option<(v5_arq::adapt::Carrier, Option<f32>)>| {
        m.map(|(c, mer)| json!({ "name": c.name(), "mer_db": mer }))
    };
    json!({
        "kind": "status",
        "doing": match s.doing {
            Doing::Idle => "idle",
            Doing::Sending => "sending",
            Doing::Receiving => "receiving",
            Doing::Holding => "holding",
            Doing::Waiting => "waiting",
            Doing::Quiet => "quiet",
        },
        "peer": s.peer.map(|p| p.to_string()),
        "caller": s.caller,
        "up": s.up,
        "closing": s.closing,
        "tries": s.tries.0,
        "tries_max": s.tries.1,
        "round": s.round,
        "level_dbfs": s.level_dbfs,
        "sends": mode(s.sends),
        "receives": mode(s.receives),
    })
}

fn ended(e: &End) -> &'static str {
    match e {
        End::Disconnected(Reason::Normal) => "normal",
        End::Disconnected(Reason::Abort) => "abort",
        End::Disconnected(Reason::LinkFailure) => "link_failure",
        End::Disconnected(Reason::Overmodulated) => "peer_too_loud",
        End::NoAnswer => "no_answer",
        End::TooLoud => "too_loud",
    }
}

#[tauri::command(async)]
fn load(app: State<'_, App>) -> Result<Value, String> {
    let name = app.path.file_stem().map(|n| n.to_string_lossy());
    let running = lock(&app.running).is_some();
    Ok(json!({
        "name": name,
        "path": app.path,
        "settings": app.settings()?,
        "running": running,
        "status": *lock(&app.status),
        "level_min": LEVEL_RANGE_DBFS.0,
        "level_warning": LEVEL_WARNING_DBFS,
    }))
}

#[tauri::command(async)]
fn list_devices() -> Result<Value, String> {
    // Same labels as the modem window: the card description for an ALSA
    // card, the name of the sound server for the virtual devices.
    let names = |l: Vec<DeviceInfo>| -> Vec<Value> {
        l.into_iter()
            .map(|d| json!({ "name": d.name, "label": d.friendly_name }))
            .collect()
    };
    Ok(json!({
        "inputs": names(devices::list_input_devices().map_err(|e| e.to_string())?),
        "outputs": names(devices::list_output_devices().map_err(|e| e.to_string())?),
        "ports": ptt::list_ports(),
    }))
}

/// Writes the settings and starts the TNC again with them.
#[tauri::command(async)]
fn save(handle: AppHandle, app: State<'_, App>, settings: Settings) -> Result<(), String> {
    app.check_idle()?;
    if let Some(dir) = app.path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    settings.write(&app.path)?;
    app.stop();
    app.start(&handle)
}

#[tauri::command(async)]
fn start(handle: AppHandle, app: State<'_, App>) -> Result<(), String> {
    app.start(&handle)
}

#[tauri::command(async)]
fn stop(app: State<'_, App>) {
    app.stop();
}

/// Ends the session at once.
#[tauri::command(async)]
fn abort(app: State<'_, App>) {
    if let Some(r) = lock(&app.running).as_ref() {
        r.handle.abort();
    }
}

/// Keys the radio for a second, without audio, with the PTT of `settings`.
#[tauri::command(async)]
fn test_ptt(handle: AppHandle, app: State<'_, App>, settings: Settings) -> Result<(), String> {
    app.check_idle()?;
    if settings.ptt.is_none() {
        return Err("err.no_ptt".into());
    }
    let was = app.stop();
    let result = settings.open_ptt().and_then(|p| {
        let keyed = ptt::engage(&p).is_some();
        std::thread::sleep(PTT_TEST);
        ptt::release(&p);
        keyed.then_some(()).ok_or("err.ptt".into())
    });
    if was {
        app.start(&handle)?;
    }
    result
}

fn settings_path(arg: Option<String>) -> PathBuf {
    let arg = arg.unwrap_or_else(|| "station".into());
    if Path::new(&arg).extension().is_some_and(|e| e == "toml") {
        return arg.into();
    }
    let name: String = arg
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dirs::config_dir()
        .unwrap_or_default()
        .join("newmodem-v5-tnc")
        .join(name + ".toml")
}

fn main() {
    // WebKitGTK, as in the modem window: with the DMA-BUF renderer or native
    // Wayland the page is not always repainted (constellation, progress bars
    // left behind). A value already set by the environment wins: the Flatpak
    // runtime renders in software without the DMA-BUF renderer and sets
    // WEBKIT_DISABLE_DMABUF_RENDERER=0.
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
        if std::env::var_os("GDK_BACKEND").is_none() {
            std::env::set_var("GDK_BACKEND", "x11");
        }
    }
    let path = settings_path(std::env::args().nth(1));
    let title = format!(
        "NewModem V5 TNC - {}",
        path.file_stem().unwrap_or_default().to_string_lossy()
    );
    tauri::Builder::default()
        .manage(App {
            path,
            running: Mutex::new(None),
            status: Mutex::new(Value::Null),
        })
        .setup(move |app| {
            if let Some(w) = app.get_webview_window("main") {
                w.set_title(&title)?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load,
            list_devices,
            save,
            start,
            stop,
            abort,
            test_ptt
        ])
        .build(tauri::generate_context!())
        .expect("build the window")
        .run(|app, event| {
            // The PTT is off before the program ends.
            if let tauri::RunEvent::Exit = event {
                app.state::<App>().stop();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_file_per_station() {
        let file = |a: &str| settings_path(Some(a.into()));
        assert!(settings_path(None).ends_with("newmodem-v5-tnc/station.toml"));
        assert!(file("radio-2").ends_with("newmodem-v5-tnc/radio-2.toml"));
        assert!(file("../x").ends_with("newmodem-v5-tnc/___x.toml"));
        assert_eq!(file("C:/a/b.toml"), PathBuf::from("C:/a/b.toml"));
    }
}
