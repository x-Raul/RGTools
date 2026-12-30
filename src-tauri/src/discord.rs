//! Estado de Discord: lo que suena en Apple Music, en el perfil del usuario.
//!
//! Se habla con el Discord abierto en este PC por su tubería local
//! (`\\.\pipe\discord-ipc-N`); RG Tools no manda nada a internet por esto.
//! Protocolo: <https://docs.discord.com/developers/topics/rpc>.
//!
//! Un solo hilo (`rg-discord`), que no existe hasta que se enciende el ajuste y
//! duerme mientras no cambie la canción. Si Discord está cerrado se vuelve a
//! intentar con el cambio siguiente: sin sondeo.

use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::{Condvar, Mutex, Once, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{json, Value};
use windows::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

use crate::lock::lock;
use crate::overlay::NowPlaying;

/// "Application ID" de la app de Discord de RG Tools. Es público. Su nombre es
/// lo que sale tras "Escuchando". Vacío: la función no está disponible.
const APP_ID: &str = "1587336184172912692";

/// Lo que se espera a que se asiente un cambio (saltar canciones, buscar).
const SETTLE: Duration = Duration::from_secs(1);
/// Y tras cada aviso: Discord admite unos 5 cada 20 s.
const REST: Duration = Duration::from_secs(3);
/// Diferencia (s) en el inicio que no merece otro aviso.
const DRIFT: i64 = 2;

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;

#[derive(Clone, Debug, Default, PartialEq)]
struct Track {
    title: String,
    artist: String,
    album: String,
    cover: String,
    link: String,
    /// Cuándo empezó, en segundos Unix.
    start: i64,
    /// Duración (s); 0 si no se sabe.
    dur: i64,
}

struct State {
    on: bool,
    track: Option<Track>,
}

impl State {
    /// Lo que Discord debería enseñar ahora.
    fn wanted(&self) -> Option<&Track> {
        self.track.as_ref().filter(|_| self.on)
    }
}

static STATE: Mutex<State> = Mutex::new(State { on: false, track: None });
static WAKE: Condvar = Condvar::new();

/// Solo en desarrollo: `MUSICRG_DISCORD_ID` prueba con otra app de Discord.
#[cfg(debug_assertions)]
fn app_id() -> String {
    std::env::var("MUSICRG_DISCORD_ID").unwrap_or_else(|_| APP_ID.into())
}

#[cfg(not(debug_assertions))]
fn app_id() -> String {
    APP_ID.into()
}

/// ¿Tiene esta versión una app de Discord con la que presentarse?
pub fn ready() -> bool {
    !app_id().is_empty()
}

pub fn set_enabled(on: bool) {
    static THREAD: Once = Once::new();
    let on = on && ready();
    lock(&STATE).on = on;
    WAKE.notify_one();
    if on {
        THREAD.call_once(|| {
            let _ = std::thread::Builder::new().name("rg-discord".into()).spawn(run);
        });
    }
}

/// Lo que cuenta la página de Apple Music. En pausa no se enseña nada.
pub fn now_playing(np: &NowPlaying, album: String, cover: String, link: String) {
    let track = np.playing.then(|| Track {
        title: np.title.clone(),
        artist: np.artist.clone(),
        album,
        // Lo que manda la página acaba en un perfil público: solo URL de Apple.
        cover: Some(cover).filter(|u| crate::art::allowed(u)).unwrap_or_default(),
        link: Some(link).filter(|u| crate::player::is_apple(u)).unwrap_or_default(),
        start: UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs() as i64) - np.pos as i64,
        dur: np.dur as i64,
    });
    lock(&STATE).track = track;
    WAKE.notify_one();
}

/// El reproductor se cerró.
pub fn clear() {
    lock(&STATE).track = None;
    WAKE.notify_one();
}

/// ¿Se vería igual en Discord?
fn same(a: Option<&Track>, b: Option<&Track>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a.start - b.start).abs() <= DRIFT && *a == Track { start: a.start, ..b.clone() },
        (a, b) => a.is_none() && b.is_none(),
    }
}

fn run() {
    let mut pipe: Option<File> = None;
    // Lo último que se intentó enseñar, saliera bien o no.
    let mut last: Option<Track> = None;
    loop {
        {
            let mut st = lock(&STATE);
            while same(st.wanted(), last.as_ref()) {
                st = WAKE.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        }
        std::thread::sleep(SETTLE);
        let (on, want) = {
            let st = lock(&STATE);
            (st.on, st.wanted().cloned())
        };
        if !same(want.as_ref(), last.as_ref()) {
            show(&mut pipe, want.as_ref());
            last = want;
        }
        if !on {
            pipe = None;
        }
        std::thread::sleep(REST);
    }
}

/// Enseña `track` (o nada), conectando si hace falta. Si la conexión que había
/// ya no vale (Discord se reinició), prueba una vez con otra.
fn show(pipe: &mut Option<File>, track: Option<&Track>) {
    let activity = track.map_or(Value::Null, activity);
    if let Some(p) = pipe {
        if set_activity(p, &activity).is_ok() {
            return;
        }
        *pipe = None;
    }
    // Sin conexión, Discord ya no enseña nada nuestro.
    if track.is_none() {
        return;
    }
    let Some(mut p) = open() else { return };
    match handshake(&mut p, &app_id()).and_then(|()| set_activity(&mut p, &activity)) {
        Ok(()) => *pipe = Some(p),
        Err(e) => crate::log::line(&format!("discord: {e}")),
    }
}

/// La tubería del Discord abierto; `None` si no hay ninguno.
fn open() -> Option<File> {
    (0..10).find_map(|i| {
        OpenOptions::new()
            .read(true)
            .write(true)
            // Quien esté al otro lado no puede actuar en nombre del usuario.
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(format!(r"\\.\pipe\discord-ipc-{i}"))
            .ok()
    })
}

fn handshake(s: &mut (impl Read + Write), id: &str) -> Result<()> {
    send(s, HANDSHAKE, &json!({ "v": 1, "client_id": id }))?;
    answer(s, |v| v["evt"] == "READY").map(|_| ())
}

fn set_activity(s: &mut (impl Read + Write), activity: &Value) -> Result<()> {
    let nonce = UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos()).to_string();
    let args = json!({ "pid": std::process::id(), "activity": activity });
    send(s, FRAME, &json!({ "cmd": "SET_ACTIVITY", "args": args, "nonce": nonce }))?;
    let v = answer(s, |v| v["nonce"] == nonce.as_str())?;
    if v["evt"] == "ERROR" {
        // La conexión sigue bien: solo se rechazó esto. Sin el texto, que
        // podría llevar el nombre de la canción.
        crate::log::line(&format!("discord: activity rejected ({})", v["data"]["code"]));
    }
    Ok(())
}

/// Cabecera (operación y tamaño, en little-endian) y JSON, de una vez.
fn send(s: &mut impl Write, op: u32, v: &Value) -> Result<()> {
    let body = v.to_string();
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend(op.to_le_bytes());
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body.as_bytes());
    s.write_all(&out)
}

/// Lee hasta el mensaje que cumple `is`, contestando a los ping.
fn answer(s: &mut (impl Read + Write), is: impl Fn(&Value) -> bool) -> Result<Value> {
    loop {
        let mut head = [0u8; 8];
        s.read_exact(&mut head)?;
        let [a, b, c, d, e, f, g, h] = head;
        let (op, len) = (u32::from_le_bytes([a, b, c, d]), u32::from_le_bytes([e, f, g, h]));
        if len > 1 << 20 {
            return Err(Error::new(ErrorKind::InvalidData, "message too long"));
        }
        let mut body = vec![0u8; len as usize];
        s.read_exact(&mut body)?;
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        match op {
            CLOSE => return Err(Error::new(ErrorKind::ConnectionAborted, format!("closed by Discord ({})", v["code"]))),
            PING => send(s, PONG, &v)?,
            FRAME if is(&v) => return Ok(v),
            _ => {}
        }
    }
}

/// Texto como lo admite Discord: de 2 a 128 caracteres.
fn text(s: &str) -> String {
    let mut t: String = s.trim().chars().take(128).collect();
    if t.chars().count() == 1 {
        t.push('\u{200b}'); // invisible: hay canciones de una letra
    }
    t
}

fn activity(t: &Track) -> Value {
    // `status_display_type` 1: "Escuchando <artista>" en la lista de miembros.
    let mut v = json!({ "type": 2, "details": text(&t.title), "status_display_type": 1, "instance": false });
    let mut put = |key: &str, s: String| {
        if !s.is_empty() {
            v[key] = s.into();
        }
    };
    put("state", text(&t.artist));
    put("details_url", t.link.clone());
    if t.artist.trim().is_empty() {
        v["status_display_type"] = 2.into(); // sin artista, el título
    }
    if t.dur > 0 {
        v["timestamps"] = json!({ "start": t.start, "end": t.start + t.dur });
    }
    if !t.cover.is_empty() {
        v["assets"] = json!({ "large_image": t.cover });
        let album = text(&t.album);
        if !album.is_empty() {
            v["assets"]["large_text"] = album.into();
        }
    }
    if !t.link.is_empty() {
        v["buttons"] = json!([{ "label": "Play on Apple Music", "url": t.link }]);
    }
    v
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn track() -> Track {
        Track {
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            cover: "https://is1-ssl.mzstatic.com/a/512x512bb.jpg".into(),
            link: "https://music.apple.com/es/song/1".into(),
            start: 1000,
            dur: 200,
        }
    }

    /// Lo que "Discord" contesta y lo que se le escribió.
    struct Fake(Cursor<Vec<u8>>, Vec<u8>);

    impl Read for Fake {
        fn read(&mut self, b: &mut [u8]) -> Result<usize> {
            self.0.read(b)
        }
    }

    impl Write for Fake {
        fn write(&mut self, b: &[u8]) -> Result<usize> {
            self.1.write(b)
        }
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn fake(messages: &[(u32, Value)]) -> Fake {
        let mut all = Vec::new();
        for (op, v) in messages {
            send(&mut all, *op, v).unwrap();
        }
        Fake(Cursor::new(all), Vec::new())
    }

    #[test]
    fn a_song_has_everything_discord_shows() {
        let v = activity(&track());
        assert_eq!((&v["type"], &v["details"], &v["state"]), (&json!(2), &json!("Song"), &json!("Artist")));
        assert_eq!(v["timestamps"], json!({ "start": 1000, "end": 1200 }));
        assert_eq!(v["assets"]["large_text"], "Album");
        assert_eq!(v["buttons"][0]["url"], v["details_url"]);
    }

    #[test]
    fn what_is_missing_is_left_out() {
        // Discord rechaza la actividad entera por un texto vacío.
        let v = activity(&Track { title: "7".into(), ..Default::default() });
        for key in ["state", "details_url", "timestamps", "assets", "buttons"] {
            assert!(v.get(key).is_none(), "{key}");
        }
        assert_eq!(v["details"].as_str().unwrap().chars().count(), 2);
        assert_eq!(v["status_display_type"], 2);
        assert_eq!(text(&"ñ".repeat(300)).chars().count(), 128);
    }

    #[test]
    fn only_visible_changes_are_sent() {
        let (a, near) = (track(), Track { start: 1002, ..track() });
        let (seek, next) = (Track { start: 950, ..track() }, Track { title: "Other".into(), ..track() });
        assert!(same(Some(&a), Some(&near)) && same(None, None));
        assert!(!same(Some(&a), Some(&seek)) && !same(Some(&a), Some(&next)) && !same(Some(&a), None));
    }

    #[test]
    fn off_or_stopped_shows_nothing() {
        assert!(State { on: false, track: Some(track()) }.wanted().is_none());
        assert!(State { on: true, track: None }.wanted().is_none());
        assert!(State { on: true, track: Some(track()) }.wanted().is_some());
    }

    #[test]
    fn the_handshake_waits_for_ready_and_answers_pings() {
        let mut s = fake(&[(PING, json!({ "n": 1 })), (FRAME, json!({ "evt": "READY" }))]);
        handshake(&mut s, "123").unwrap();
        let mut sent = Vec::new();
        send(&mut sent, HANDSHAKE, &json!({ "v": 1, "client_id": "123" })).unwrap();
        send(&mut sent, PONG, &json!({ "n": 1 })).unwrap();
        assert_eq!(s.1, sent);
    }

    /// Contra una tubería de verdad: el Discord abierto (o uno de mentira), con
    /// el ID de `MUSICRG_DISCORD_ID`. `MUSICRG_DISCORD_HOLD`: segundos que se ve.
    #[test]
    #[ignore = "necesita Discord abierto"]
    fn live() {
        let mut pipe = None;
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
        show(&mut pipe, Some(&Track { start: now, ..track() }));
        assert!(pipe.is_some(), "Discord no aceptó la conexión");
        let hold = std::env::var("MUSICRG_DISCORD_HOLD").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        std::thread::sleep(Duration::from_secs(hold));
        show(&mut pipe, None);
        assert!(pipe.is_some());
    }

    #[test]
    fn a_close_or_a_broken_message_is_an_error() {
        assert!(handshake(&mut fake(&[(CLOSE, json!({ "code": 4000 }))]), "bad").is_err());
        assert!(handshake(&mut fake(&[]), "123").is_err());
        let huge = [FRAME.to_le_bytes(), u32::MAX.to_le_bytes()].concat();
        assert!(handshake(&mut Fake(Cursor::new(huge), Vec::new()), "123").is_err());
    }
}
