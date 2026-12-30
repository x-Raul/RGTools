//! Las descargas del navegador en el notch: si hay alguna en marcha y cuál
//! acaba de terminar.
//!
//! Mientras bajan, los navegadores las guardan en Descargas con otro nombre
//! (`.crdownload`, `.part`...) y al acabar les ponen el suyo. Aquí se vigila esa
//! carpeta (`ReadDirectoryChangesW`): el hilo duerme hasta que Windows avisa y
//! solo mira los tamaños mientras algo baja.
//!
//! Lo que falta no se sabe (el total solo lo tiene el navegador), así que no
//! hay porcentaje. No se lee el contenido de nada, ni sale nada del PC.
//!
//! Sobre `unsafe`: la carpeta y los eventos son handles que posee el hilo
//! `rg-downloads`, y el búfer vive más que cada lectura.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{Owned, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::ui::HWND_SEARCH;
use crate::lock::lock;

/// Cambió algo: la ventana lo recoge con `take`.
pub const WM_DOWNLOADS: u32 = WM_APP + 23;
/// Cómo acaban los nombres a medias: Chrome, Edge y Brave; Firefox; Opera.
const PARTIAL: [&str; 3] = ["crdownload", "part", "opdownload"];
/// Sin crecer este rato, está en pausa o abandonada.
const STALLED: Duration = Duration::from_secs(20);
/// Una en pausa se vuelve a mirar durante este tiempo, por si sigue.
const FORGET: Duration = Duration::from_secs(3600);
const LOOK_MS: u32 = 1_000;
const LOOK_PAUSED_MS: u32 = 10_000;

/// Una descarga a medias.
struct Partial {
    size: u64,
    /// La última vez que creció (`None`: ya estaba y no se ha movido).
    grew: Option<Instant>,
}

fn is_partial(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|x| PARTIAL.iter().any(|p| x.eq_ignore_ascii_case(p)))
}

/// Repasa la carpeta. `first`: lo que ya hubiera pueden ser restos de otro día.
fn look(dir: &Path, seen: &mut HashMap<PathBuf, Partial>, first: bool) {
    let mut now = HashMap::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if !is_partial(&e.file_name().to_string_lossy()) {
            continue;
        }
        let path = e.path();
        // El tamaño que da la lista se atrasa mientras el archivo está abierto.
        let Ok(size) = std::fs::metadata(&path).map(|m| m.len()) else { continue };
        let grew = match seen.get(&path) {
            Some(old) if old.size == size => old.grew,
            None if first => None,
            _ => Some(Instant::now()),
        };
        now.insert(path, Partial { size, grew });
    }
    *seen = now;
}

/// Si algo baja ahora, y cuándo conviene volver a mirar.
fn pace(seen: &HashMap<PathBuf, Partial>) -> (bool, u32) {
    match seen.values().filter_map(|p| p.grew).map(|t| t.elapsed()).min() {
        Some(d) if d < STALLED => (true, LOOK_MS),
        Some(d) if d < FORGET => (false, LOOK_PAUSED_MS),
        _ => (false, INFINITE),
    }
}

/// Los avisos de Windows (`FILE_NOTIFY_INFORMATION` seguidos): qué pasó y a qué
/// nombre.
fn events(mut b: &[u8]) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let num = |b: &[u8], at: usize| b.get(at..at + 4).map(|n| u32::from_le_bytes([n[0], n[1], n[2], n[3]]));
    while let (Some(next), Some(what), Some(len)) = (num(b, 0), num(b, 4), num(b, 8)) {
        let Some(name) = b.get(12..12 + len as usize) else { break };
        let name: Vec<u16> = name.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        out.push((what, String::from_utf16_lossy(&name)));
        match b.get(next as usize..) {
            Some(rest) if next > 0 => b = rest,
            _ => break,
        }
    }
    out
}

/// Las que acaban de terminar: tenían nombre de a medias y ya tienen el suyo.
fn finished(events: &[(u32, String)]) -> Vec<&str> {
    events
        .windows(2)
        .filter(|w| w[0].0 == FILE_ACTION_RENAMED_OLD_NAME.0 && w[1].0 == FILE_ACTION_RENAMED_NEW_NAME.0)
        .filter(|w| is_partial(&w[0].1) && !is_partial(&w[1].1))
        .map(|w| w[1].1.as_str())
        .collect()
}

// -- Encender, apagar y contarlo ------------------------------------------------

struct Shared {
    /// Evento para parar el hilo en marcha.
    stop: Option<isize>,
    /// Sube al encender y al apagar: lo que diga un hilo viejo no cuenta.
    turn: u32,
    busy: bool,
    done: Option<PathBuf>,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared { stop: None, turn: 0, busy: false, done: None });

/// La carpeta Descargas del usuario (puede estar en otro disco).
pub fn folder() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("MUSICRG_DOWNLOADS_DIR") {
        return Some(p.into());
    }
    // SAFETY: el texto que devuelve se copia y se suelta aquí mismo.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0.cast()));
        s.map(PathBuf::from)
    }
}

/// Enciende o apaga los avisos; apagados no queda ni el hilo.
pub fn set_enabled(on: bool) {
    let mut s = lock(&SHARED);
    if on == s.stop.is_some() {
        return;
    }
    s.turn += 1;
    (s.busy, s.done) = (false, None);
    if on {
        // SAFETY: evento sin nombre; lo cierra el hilo al acabar.
        let Ok(ev) = (unsafe { CreateEventW(None, true, false, None) }) else { return };
        let (ev, turn) = (ev.0 as isize, s.turn);
        s.stop = Some(ev);
        let ok = std::thread::Builder::new().name("rg-downloads".into()).spawn(move || {
            // Mientras siga apuntado, `set_enabled` puede usar el evento: si
            // `run` vuelve antes de tiempo, se espera.
            // SAFETY: el evento es de este hilo, que lo cierra al final.
            unsafe {
                run(HANDLE(ev as _), turn);
                WaitForSingleObject(HANDLE(ev as _), INFINITE);
                let _ = CloseHandle(HANDLE(ev as _));
            }
        });
        if ok.is_err() {
            s.stop = None;
        }
    } else if let Some(ev) = s.stop.take() {
        // SAFETY: el hilo no lo cierra hasta que se señala.
        let _ = unsafe { SetEvent(HANDLE(ev as _)) };
    }
    drop(s);
    post();
}

/// Si algo está bajando y, una sola vez, lo que haya terminado.
pub fn take() -> (bool, Option<PathBuf>) {
    let mut s = lock(&SHARED);
    (s.busy, s.done.take())
}

fn post() {
    let h = HWND_SEARCH.load(Ordering::Acquire);
    if h != 0 {
        // SAFETY: sin punteros; si la ventana ya no existe, solo falla.
        let _ = unsafe { PostMessageW(Some(HWND(h as _)), WM_DOWNLOADS, WPARAM(0), LPARAM(0)) };
    }
}

fn publish(turn: u32, busy: bool, done: Option<PathBuf>) {
    let mut s = lock(&SHARED);
    if s.turn != turn || (s.busy == busy && done.is_none()) {
        return;
    }
    s.busy = busy;
    s.done = done.or_else(|| s.done.take());
    drop(s);
    post();
}

/// Vigila la carpeta hasta que se señala `stop`.
unsafe fn run(stop: HANDLE, turn: u32) {
    let Some(dir) = folder() else { return };
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED;
    let Ok(folder) = CreateFileW(&HSTRING::from(dir.as_path()), FILE_LIST_DIRECTORY.0, share, None, OPEN_EXISTING, flags, None) else {
        crate::log::line("downloads: no folder to watch");
        return;
    };
    let folder = Owned::new(folder);
    let Ok(wake) = CreateEventW(None, true, false, None) else { return };
    let wake = Owned::new(wake);
    // Alineado a 4 bytes, como pide la API.
    let mut buf = [0u32; 4096];
    let size = std::mem::size_of_val(&buf);
    let mut seen = HashMap::new();
    let mut first = true;
    loop {
        let mut io = OVERLAPPED { hEvent: *wake, ..Default::default() };
        if ReadDirectoryChangesW(*folder, buf.as_mut_ptr().cast(), size as u32, false, FILE_NOTIFY_CHANGE_FILE_NAME, None, Some(&raw mut io), None).is_err() {
            crate::log::line("downloads: cannot watch the folder");
            publish(turn, false, None);
            return;
        }
        let got = loop {
            look(&dir, &mut seen, std::mem::take(&mut first));
            let (busy, ms) = pace(&seen);
            publish(turn, busy, None);
            let got = WaitForMultipleObjects(&[stop, *wake], false, ms);
            if got != WAIT_TIMEOUT {
                break got;
            }
        };
        if got.0 != WAIT_OBJECT_0.0 + 1 {
            // `buf` e `io` no se sueltan hasta que Windows acaba con ellos.
            let _ = CancelIoEx(*folder, Some(&raw const io));
            let mut n = 0;
            let _ = GetOverlappedResult(*folder, &raw const io, &raw mut n, true);
            return;
        }
        let mut n = 0;
        let _ = GetOverlappedResult(*folder, &raw const io, &raw mut n, true);
        // SAFETY: Windows escribió `n` bytes, y nunca más de los que caben.
        let bytes = std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), (n as usize).min(size));
        let events = events(bytes);
        if let Some(path) = finished(&events).last().map(|name| dir.join(name)).filter(|p| p.is_file()) {
            look(&dir, &mut seen, false);
            publish(turn, pace(&seen).0, Some(path));
        }
        let _ = ResetEvent(*wake);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(what: FILE_ACTION, name: &str) -> (u32, String) {
        (what.0, name.into())
    }

    #[test]
    fn a_download_ends_when_it_gets_its_own_name() {
        let (old, new) = (FILE_ACTION_RENAMED_OLD_NAME, FILE_ACTION_RENAMED_NEW_NAME);
        let chrome = [
            ev(FILE_ACTION_ADDED, "Unconfirmed 12.crdownload"),
            ev(old, "Unconfirmed 12.crdownload"),
            ev(new, "app.zip.crdownload"),
            ev(old, "app.zip.crdownload"),
            ev(new, "app.zip"),
        ];
        assert_eq!(finished(&chrome), ["app.zip"]);
        let firefox = [ev(FILE_ACTION_REMOVED, "a.pdf"), ev(old, "x1Yz.pdf.PART"), ev(new, "a.pdf")];
        assert_eq!(finished(&firefox), ["a.pdf"]);
        // Cancelarla o cambiar el nombre a otro archivo no es acabar.
        assert_eq!(finished(&[ev(FILE_ACTION_REMOVED, "app.zip.crdownload")]).len(), 0);
        assert_eq!(finished(&[ev(old, "a.txt"), ev(new, "b.txt")]).len(), 0);
    }

    #[test]
    fn reads_what_windows_reports() {
        let entry = |next: u32, what: u32, name: &str| {
            let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let mut b = [next, what, name.len() as u32].map(u32::to_le_bytes).concat();
            b.extend(name);
            b.resize(b.len().max(next as usize), 0);
            b
        };
        let all = [entry(28, 4, "añ.part"), entry(0, 5, "b")].concat();
        assert_eq!(events(&all), [(4, "añ.part".to_string()), (5, "b".to_string())]);
        assert!(events(&[]).is_empty() && events(&all[..20]).is_empty());
    }

    #[test]
    fn leftovers_and_paused_downloads_are_not_running() {
        let one = |grew| HashMap::from([(PathBuf::from("a.part"), Partial { size: 1, grew })]);
        assert_eq!(pace(&one(None)), (false, INFINITE));
        assert_eq!(pace(&one(Some(Instant::now()))), (true, LOOK_MS));
        if let Some(t) = Instant::now().checked_sub(STALLED) {
            assert_eq!(pace(&one(Some(t))), (false, LOOK_PAUSED_MS));
        }
        assert_eq!(pace(&HashMap::new()), (false, INFINITE));
    }
}
