//! Google Calendar en el notch, de solo lectura, con la "dirección secreta en
//! formato iCal" que da Google. Quien la tenga puede leer el calendario: se
//! guarda cifrada con el usuario de Windows, no se escribe en el registro y lo
//! que se baja no pasa por ninguna caché en disco.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{LocalFree, HLOCAL, SYSTEMTIME};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;

use super::cal::{civil, day_of, today, Event};
use super::ics;

const HOST: &str = "calendar.google.com";
const MAX_BYTES: usize = 32 << 20;
/// Días que se leen hacia atrás y hacia delante.
const SPAN: i32 = 370;

/// La dirección cambió: lo que haya ya no vale.
static CHANGED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fail {
    /// Sin red, o Google no responde.
    Offline,
    /// Google contesta que esa dirección no vale.
    Refused,
}

/// Solo la dirección de un calendario de Google. `None` si no lo es.
pub fn clean(input: &str) -> Option<String> {
    let s = input.trim();
    if s.len() > 2000 {
        return None;
    }
    let url = tauri::Url::parse(s).ok()?;
    let ok = url.scheme() == "https"
        && url.host_str() == Some(HOST)
        && url.port().is_none()
        && url.username().is_empty()
        && url.path().starts_with("/calendar/ical/")
        && url.path().rsplit('.').next() == Some("ics");
    ok.then(|| format!("https://{HOST}{}", url.path()))
}

fn file() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("MUSICRG_NOOK_FILE") {
        return Some(PathBuf::from(p).with_extension("gcal"));
    }
    crate::settings::local_dir().map(|d| d.join("gcal.dat"))
}

pub fn connected() -> bool {
    file().is_some_and(|p| p.exists())
}

/// Guarda la dirección (ya comprobada) o, con `None`, la olvida.
pub fn save(url: Option<&str>) {
    let Some(p) = file() else { return };
    let done = match url {
        Some(u) => crypt(u.as_bytes(), true).is_some_and(|b| std::fs::write(&p, b).is_ok()),
        None => !p.exists() || std::fs::remove_file(&p).is_ok(),
    };
    if !done {
        crate::log::line("calendar: could not save the address");
    }
    CHANGED.store(true, Ordering::Release);
}

/// ¿Cambió la dirección desde la última vez que se preguntó?
pub fn take_changed() -> bool {
    CHANGED.swap(false, Ordering::AcqRel)
}

/// Cifra o descifra con la clave del usuario de Windows.
fn crypt(data: &[u8], lock: bool) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` apunta a `data`, que vive toda la llamada y no se
    // escribe; lo que devuelve Windows se copia y se suelta una sola vez.
    unsafe {
        if lock {
            CryptProtectData(&raw const input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &raw mut out).ok()?;
        } else {
            CryptUnprotectData(&raw const input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &raw mut out).ok()?;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        Some(v)
    }
}

/// Los eventos de Google; `None` si no hay dirección puesta. Bloquea: solo
/// desde un hilo propio.
pub fn fetch() -> Result<Option<Vec<Event>>, Fail> {
    let Some(sealed) = file().and_then(|p| std::fs::read(p).ok()) else { return Ok(None) };
    // Cifrada por otro usuario o dañada: como si no valiera.
    let url = crypt(&sealed, false).and_then(|b| String::from_utf8(b).ok()).and_then(|u| clean(&u)).ok_or(Fail::Refused)?;
    let day = today();
    let body = download(&url)?;
    ics::parse(&body, day - SPAN, day + SPAN, &to_local).map(Some).ok_or(Fail::Refused)
}

/// Minutos UTC → minutos en la hora de este PC (con su horario de verano).
fn to_local(utc: i64) -> i64 {
    let (y, m, d) = civil(utc.div_euclid(1440) as i32);
    let min = utc.rem_euclid(1440) as u16;
    let t = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDay: d as u16, wHour: min / 60, wMinute: min % 60, ..Default::default() };
    let mut l = SYSTEMTIME::default();
    // SAFETY: las dos estructuras son locales y viven toda la llamada.
    if unsafe { SystemTimeToTzSpecificLocalTime(None, &raw const t, &raw mut l) }.is_err() {
        return utc;
    }
    i64::from(day_of(i32::from(l.wYear), i32::from(l.wMonth), i32::from(l.wDay))) * 1440 + i64::from(l.wHour) * 60 + i64::from(l.wMinute)
}

/// Un asa de `WinHTTP` que se cierra sola.
struct Net(*mut core::ffi::c_void);

impl Net {
    fn new(h: *mut core::ffi::c_void) -> Result<Self, Fail> {
        if h.is_null() { Err(Fail::Offline) } else { Ok(Self(h)) }
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        // SAFETY: el asa es nuestra, no es nula y se cierra una sola vez.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Con `WinHTTP`, que no guarda nada en disco.
fn download(url: &str) -> Result<Vec<u8>, Fail> {
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("MUSICRG_NOOK_ICS") {
        return std::fs::read(p).map_err(|_| Fail::Offline);
    }
    let path = url.strip_prefix("https://").and_then(|u| u.strip_prefix(HOST)).ok_or(Fail::Refused)?;
    let off = |_| Fail::Offline;
    // SAFETY: cada asa la cierra `Net`, en orden inverso al de abrirse; los
    // textos y el búfer viven más que la llamada que los usa.
    unsafe {
        let session = Net::new(WinHttpOpen(w!("RG Tools"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 20_000).map_err(off)?;
        let host = Net::new(WinHttpConnect(session.0, &HSTRING::from(HOST), 443, 0))?;
        let path = HSTRING::from(path);
        let req = Net::new(WinHttpOpenRequest(host.0, w!("GET"), &path, PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(off)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(off)?;
        let (mut status, mut len) = (0u32, 4u32);
        let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        WinHttpQueryHeaders(req.0, what, PCWSTR::null(), Some((&raw mut status).cast()), &raw mut len, std::ptr::null_mut()).map_err(off)?;
        match status {
            200 => {}
            400..=499 if status != 408 && status != 429 => return Err(Fail::Refused),
            _ => return Err(Fail::Offline),
        }
        let (mut out, mut buf) = (Vec::new(), vec![0u8; 64 << 10]);
        loop {
            let mut n = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &raw mut n).map_err(off)?;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&buf[..n as usize]);
            if out.len() > MAX_BYTES {
                return Err(Fail::Refused);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_google_calendar_addresses() {
        let good = "https://calendar.google.com/calendar/ical/me%40example.com/private-0a1b/basic.ics";
        assert_eq!(clean(&format!("  {good}\n")).as_deref(), Some(good));
        for bad in [
            "",
            "http://calendar.google.com/calendar/ical/a/basic.ics",
            "https://calendar.google.com.evil.com/calendar/ical/a/basic.ics",
            "https://a@calendar.google.com/calendar/ical/a/basic.ics",
            "https://calendar.google.com/calendar/embed?src=a",
            "https://evil.com/calendar/ical/a/basic.ics",
        ] {
            assert_eq!(clean(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_address_is_sealed() {
        let sealed = crypt(b"secret address", true).unwrap_or_default();
        assert!(!sealed.windows(6).any(|w| w == b"secret"));
        assert_eq!(crypt(&sealed, false).as_deref(), Some(&b"secret address"[..]));
        assert_eq!(crypt(b"junk", false), None);
    }

    /// Pregunta a Google de verdad por una dirección que no existe.
    #[test]
    #[ignore = "usa la red"]
    fn real_service_refuses_a_made_up_address() {
        assert_eq!(download("https://calendar.google.com/calendar/ical/nobody/private-0/basic.ics"), Err(Fail::Refused));
    }
}
