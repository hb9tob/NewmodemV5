//! Local diagnostic log of the GUI process (`newmodem.log`), the crash
//! marker of the previous launch and the fatal-error dialog.
//!
//! Unlike the modem journal (`modem_journal`), this file is never
//! published: it names devices, ports and paths, which is what an operator
//! needs to see where a launch stopped. Every line is written straight to
//! the file (no buffer), so the last line survives a process that dies on
//! the next instruction.
//!
//! A launch writes a marker file and a clean exit removes it: a marker found
//! at start-up means the previous launch crashed or was killed.

use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::settings;

pub const LOG_FILE: &str = "newmodem.log";
/// Beyond this size at start-up the log moves to `newmodem.log.1`.
const ROTATE_BYTES: u64 = 2 << 20;
const RUNNING_MARKER: &str = "running.marker";

struct Log {
    file: Option<File>,
    path: PathBuf,
}

static LOG: OnceLock<Mutex<Log>> = OnceLock::new();
static PREVIOUS_CRASHED: AtomicBool = AtomicBool::new(false);
static FATAL_SHOWN: AtomicBool = AtomicBool::new(false);

/// Directory of the log: next to the received files, where an operator
/// looks first.
pub fn log_dir() -> PathBuf {
    crate::default_save_dir()
}

/// Directory of the marker: the application's local data.
fn marker_path() -> PathBuf {
    settings::portable_root()
        .unwrap_or_else(|| {
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(settings::APP_DIR)
        })
        .join(RUNNING_MARKER)
}

/// Open the log (rotating it when large), read and rewrite the crash
/// marker. First call of `main`; a log that cannot open only costs the log.
pub fn init() {
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(LOG_FILE);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
        let _ = std::fs::rename(&path, dir.join(format!("{LOG_FILE}.1")));
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| eprintln!("[app_log] cannot open {}: {e}", path.display()))
        .ok();
    let _ = LOG.set(Mutex::new(Log { file, path }));

    let marker = marker_path();
    let previous = std::fs::read_to_string(&marker).ok();
    PREVIOUS_CRASHED.store(previous.is_some(), Ordering::SeqCst);
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        &marker,
        format!("pid={} started={}\n", std::process::id(), timestamp()),
    );

    write_raw(&format!(
        "\n==================== {} ====================\n",
        timestamp()
    ));
    log(
        "start",
        format!(
            "NewModem V5 {} (commit {}), pid {}, {} {}, exe {}",
            env!("CARGO_PKG_VERSION"),
            env!("NEWMODEM_COMMIT"),
            std::process::id(),
            std::env::consts::OS,
            std::env::consts::ARCH,
            std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|e| format!("? ({e})")),
        ),
    );
    log(
        "start",
        format!(
            "args {:?}, portable {}",
            std::env::args().skip(1).collect::<Vec<_>>(),
            settings::portable_root().is_some()
        ),
    );
    match previous {
        Some(p) => log(
            "start",
            format!(
                "PREVIOUS LAUNCH DID NOT END CLEANLY ({}): RX not started, settings tab opened",
                p.trim()
            ),
        ),
        None => log("start", "previous launch ended cleanly"),
    }
}

/// The previous launch crashed or was killed.
pub fn previous_crashed() -> bool {
    PREVIOUS_CRASHED.load(Ordering::SeqCst)
}

pub fn log_path() -> PathBuf {
    LOG.get()
        .map(|l| lock(l).path.clone())
        .unwrap_or_else(|| log_dir().join(LOG_FILE))
}

/// Orderly exit: the next launch starts normally.
pub fn clean_exit(how: &str) {
    log("exit", format!("clean exit ({how})"));
    let _ = std::fs::remove_file(marker_path());
}

fn lock(m: &Mutex<Log>) -> std::sync::MutexGuard<'_, Log> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write_raw(text: &str) {
    if let Some(m) = LOG.get() {
        // `try_lock` in the crash paths would lose lines; a plain lock is
        // safe because nothing panics while holding it.
        if let Some(f) = lock(m).file.as_mut() {
            let _ = f.write_all(text.as_bytes());
            let _ = f.flush();
        }
    }
}

/// One line: UTC time, thread, tag, message.
pub fn log(tag: &str, msg: impl Display) {
    let thread = std::thread::current();
    let line = format!(
        "{} [{}] {tag}: {msg}\n",
        timestamp(),
        thread.name().unwrap_or("?")
    );
    if cfg!(debug_assertions) {
        eprint!("{line}");
    }
    write_raw(&line);
}

/// Log `what` before running `f`, then its outcome and duration: a launch
/// that dies inside `f` leaves the first line without the second.
pub fn step<T, E: Display>(
    tag: &str,
    what: &str,
    f: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    log(tag, format!("{what} ..."));
    let t0 = Instant::now();
    let r = f();
    let ms = t0.elapsed().as_millis();
    match &r {
        Ok(_) => log(tag, format!("{what}: ok ({ms} ms)")),
        Err(e) => log(tag, format!("{what}: FAILED ({ms} ms): {e}")),
    }
    r
}

/// `YYYY-MM-DD hh:mm:ss.mmm` UTC.
fn timestamp() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc(d.as_secs(), d.subsec_millis())
}

fn format_utc(secs: u64, millis: u32) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

// ------------------------------------------------------------ fatal errors

/// Record a fatal error and tell the operator before the process ends.
/// Shown once: a second fatal error during the first one only logs.
pub fn fatal(what: &str, detail: &str) {
    log("FATAL", format!("{what}: {detail}"));
    if FATAL_SHOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    let text = format!(
        "NewModem V5 a rencontré une erreur fatale et va se fermer.\n\n\
         {what}\n{detail}\n\n\
         Au prochain lancement, la réception ne démarrera pas et les \
         Paramètres s'ouvriront.\n\n\
         Détails enregistrés dans :\n{}",
        log_path().display()
    );
    show_error_dialog("NewModem V5 — erreur fatale", &text);
}

/// Panic: message, location and backtrace to the log, then the dialog.
/// With `panic = "abort"` (release) every panic ends the process.
pub fn on_panic(info: &std::panic::PanicHookInfo<'_>) {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".into());
    let at = info
        .location()
        .map(|l| format!("{}:{}", l.file(), l.line()))
        .unwrap_or_else(|| "?".into());
    let thread = std::thread::current().name().unwrap_or("?").to_string();
    let backtrace = std::backtrace::Backtrace::force_capture();
    log(
        "PANIC",
        format!("thread {thread} at {at}: {message}\nBacktrace:\n{backtrace}"),
    );
    if cfg!(panic = "abort") {
        fatal(&format!("Erreur interne (thread {thread}, {at})"), &message);
    }
}

#[cfg(windows)]
fn show_error_dialog(title: &str, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_SYSTEMMODAL,
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (t, m) = (wide(title), wide(text));
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            m.as_ptr(),
            t.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SYSTEMMODAL | MB_SETFOREGROUND,
        );
    }
}

/// No native dialog without a toolkit dependency: stderr, for a launch from
/// a terminal, and the log.
#[cfg(not(windows))]
fn show_error_dialog(title: &str, text: &str) {
    eprintln!("{title}\n{text}");
}

/// Crashes outside Rust (access violation in a driver or vendor DLL):
/// exception code, address and module to the log, then the dialog. The
/// process then ends as it would have.
#[cfg(windows)]
pub fn install_native_crash_handler() {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SetUnhandledExceptionFilter, EXCEPTION_POINTERS,
    };

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
        // SAFETY: the OS passes valid exception pointers to the filter.
        let (code, address) = unsafe {
            match info.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) {
                Some(r) => (r.ExceptionCode as u32, r.ExceptionAddress as usize),
                None => (0, 0),
            }
        };
        let module = module_of(address);
        fatal(
            &format!(
                "Exception native 0x{code:08X} ({}) dans {module}",
                exception_name(code)
            ),
            &format!("adresse 0x{address:X}"),
        );
        EXCEPTION_CONTINUE_SEARCH
    }

    // SAFETY: installs a process-wide filter with the expected signature.
    unsafe {
        SetUnhandledExceptionFilter(Some(filter));
    }
    log("start", "native crash handler installed");
}

#[cfg(not(windows))]
pub fn install_native_crash_handler() {}

#[cfg(windows)]
fn module_of(address: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    let mut module = std::ptr::null_mut();
    let mut buf = [0u16; 520];
    // SAFETY: `address` is only used as a lookup key; the buffer length is
    // passed with the buffer.
    let len = unsafe {
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        ) == 0
        {
            return "module inconnu".into();
        }
        GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize
    };
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

#[cfg(windows)]
fn exception_name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "violation d'accès mémoire",
        0xC000_001D => "instruction illégale",
        0xC000_0094 => "division entière par zéro",
        0xC000_00FD => "débordement de pile",
        0xC000_0374 => "tas corrompu",
        0xC000_0409 => "dépassement de tampon détecté",
        0x8000_0003 => "point d'arrêt",
        _ => "exception",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_format_is_civil_time() {
        assert_eq!(format_utc(0, 0), "1970-01-01 00:00:00.000Z");
        // 2026-12-14 09:05:07 UTC.
        assert_eq!(format_utc(1_797_239_107, 42), "2026-12-14 09:05:07.042Z");
        // Leap day.
        assert_eq!(format_utc(951_782_400, 0), "2000-02-29 00:00:00.000Z");
    }

    #[test]
    fn step_passes_the_result_through() {
        assert_eq!(step("t", "ok", || Ok::<_, String>(3)), Ok(3));
        assert_eq!(
            step("t", "err", || Err::<u8, _>("boom".to_string())),
            Err("boom".into())
        );
    }
}
