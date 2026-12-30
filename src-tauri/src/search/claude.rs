//! Avisos de Claude Code en el notch: qué sesiones trabajan, cuáles esperan al
//! usuario y qué dijo la que acaba de terminar.
//!
//! Claude Code guarda un JSON por sesión abierta en `~/.claude/sessions`, con
//! su nombre y su `status` (`busy`, `waiting` o `idle`, los mismos que da
//! `claude agents --json`), y lo reescribe cuando cambia. Aquí se vigila esa
//! carpeta (`ReadDirectoryChangesW`): el hilo duerme hasta que Windows avisa.
//!
//! Por qué no hooks: habría que escribir en el `settings.json` del usuario,
//! lanzar un proceso en cada turno y, si faltara `musicrg.exe`, cada turno
//! daría un error. A cambio, el sitio de estos archivos no está documentado:
//! si cambia, los avisos dejan de salir y nada más se rompe.
//!
//! Solo lee, y nada sale del PC.
//!
//! Sobre `unsafe`: archivos, procesos y eventos de Win32, con handles que
//! posee el hilo `rg-claude` y búferes que viven más que cada lectura.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Mutex;

use serde_json::Value;
use windows::core::{Owned, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::ui::HWND_SEARCH;
use crate::lock::lock;

/// Cambió algo: la ventana lo recoge con `take`.
pub const WM_CLAUDE: u32 = WM_APP + 22;
/// Lo que se deja asentar tras un aviso: cada cambio son varias escrituras, y
/// así el último mensaje ya está en su archivo.
const SETTLE_MS: u32 = 150;
/// Con un JSON a medio escribir se vuelve a mirar, estas veces como mucho.
const RETRIES: u32 = 4;
/// Trozos del final de la conversación en los que se busca lo último dicho.
const TAILS: [u64; 3] = [64 << 10, 1 << 20, 8 << 20];
/// Lo que cabe de sobra en la línea del aviso.
const LINE_CHARS: usize = 160;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum Status {
    #[default]
    Idle,
    Busy,
    Waiting,
}

/// Lo que enseña el notch.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Alert {
    pub title: String,
    pub line: String,
    /// Espera al usuario; si no, ha terminado.
    pub asks: bool,
    /// Es una descarga, no de Claude: dónde está el archivo.
    pub file: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
struct Session {
    id: String,
    name: String,
    cwd: String,
    pid: u32,
    /// Cuándo nació el proceso (FILETIME): el número se puede reutilizar.
    born: Option<u64>,
    status: Status,
    waiting_for: String,
}

impl Session {
    fn from_json(v: &Value) -> Option<Self> {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        Some(Self {
            id: v["sessionId"].as_str()?.to_string(),
            name: text("name"),
            cwd: text("cwd"),
            pid: u32::try_from(v["pid"].as_u64()?).ok()?,
            born: v["procStart"].as_str().and_then(|s| s.parse().ok()),
            status: match v["status"].as_str() {
                Some("busy") => Status::Busy,
                Some("waiting") => Status::Waiting,
                _ => Status::Idle,
            },
            waiting_for: text("waitingFor"),
        })
    }

    fn title(&self) -> String {
        let folder = self.cwd.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or_default();
        match () {
            () if !self.name.trim().is_empty() => tidy(&self.name),
            () if !folder.is_empty() => format!("Claude in {folder}"),
            () => "Claude Code".into(),
        }
    }

    fn need(&self) -> &'static str {
        match self.waiting_for.as_str() {
            "permission prompt" | "sandbox request" => "Needs your permission",
            "input needed" => "Has a question for you",
            _ => "Needs you to continue",
        }
    }
}

/// Las sesiones que merecen un aviso al pasar de `old` a `new`: las que
/// terminan y las que se paran a esperar. Una que aparece ya quieta, no.
fn changed<'a>(old: &[Session], new: &'a [Session]) -> Vec<&'a Session> {
    let was = |s: &Session| old.iter().find(|o| o.id == s.id).map(|o| o.status);
    new.iter()
        .filter(|s| match s.status {
            Status::Waiting => was(s) != Some(Status::Waiting),
            Status::Idle => was(s).is_some_and(|w| w != Status::Idle),
            Status::Busy => false,
        })
        .collect()
}

// -- Lo último que dijo ---------------------------------------------------------

#[derive(PartialEq, Eq, Debug)]
enum Last {
    Said(String),
    /// Lo paró el usuario: ya lo sabe.
    Stopped,
    /// Nada dicho en este turno.
    Quiet,
}

/// Lo último de una conversación (una línea JSON por entrada), de atrás
/// adelante. `None`: en este trozo no se sabe.
fn last_said(tail: &str) -> Option<Last> {
    for l in tail.lines().rev() {
        // Sin interpretar las demás, que pueden ser enormes.
        if !l.contains(r#""type":"assistant""#) && !l.contains(r#""type":"user""#) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        if v["isSidechain"] == true || v["isMeta"] == true {
            continue;
        }
        let content = &v["message"]["content"];
        let text = content.as_str().or_else(|| content.as_array()?.iter().rev().filter(|b| b["type"] == "text").find_map(|b| b["text"].as_str()));
        let Some(text) = text.filter(|t| !t.trim().is_empty()) else { continue };
        match v["type"].as_str() {
            Some("assistant") => return Some(Last::Said(tidy(text))),
            Some("user") if text.starts_with("[Request interrupted by user") => return Some(Last::Stopped),
            Some("user") => return Some(Last::Quiet),
            _ => {}
        }
    }
    None
}

/// En una línea, sin las marcas de Markdown y sin pasarse de largo.
fn tidy(s: &str) -> String {
    let mut out = String::new();
    let mut n = 0;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let c = match c {
            '*' | '`' | '#' | '[' => continue,
            // [texto](enlace): se queda el texto.
            ']' => {
                if chars.peek() == Some(&'(') {
                    chars.by_ref().find(|c| *c == ')');
                }
                continue;
            }
            c if c.is_whitespace() || c.is_control() => ' ',
            c => c,
        };
        if c == ' ' && (out.is_empty() || out.ends_with(' ')) {
            continue;
        }
        if n == LINE_CHARS {
            out.push('…');
            break;
        }
        out.push(c);
        n += 1;
    }
    out.trim_end().to_string()
}

/// El archivo de la conversación. La carpeta es la del proyecto con lo que no
/// sea letra o número cambiado por `-`; si no está ahí, se busca.
fn transcript(root: &Path, s: &Session) -> Option<PathBuf> {
    // El identificador acaba en una ruta: solo si parece uno.
    if s.id.is_empty() || !s.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let (projects, file) = (root.join("projects"), format!("{}.jsonl", s.id));
    let slug: String = s.cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let near = projects.join(slug).join(&file);
    if near.is_file() {
        return Some(near);
    }
    std::fs::read_dir(projects).ok()?.flatten().map(|d| d.path().join(&file)).find(|p| p.is_file())
}

/// Lee solo el final: una conversación puede pesar decenas de MB.
fn last_of(root: &Path, s: &Session) -> Last {
    let read = |path: &Path, max: u64| {
        let mut f = std::fs::File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(max))).ok()?;
        let mut buf = Vec::new();
        f.take(max).read_to_end(&mut buf).ok()?;
        Some((String::from_utf8_lossy(&buf).into_owned(), len <= max))
    };
    let Some(path) = transcript(root, s) else { return Last::Quiet };
    for max in TAILS {
        let Some((tail, whole)) = read(&path, max) else { break };
        if let Some(last) = last_said(&tail) {
            return last;
        }
        if whole {
            break;
        }
    }
    Last::Quiet
}

fn alert(root: &Path, s: &Session) -> Option<Alert> {
    let asks = s.status == Status::Waiting;
    let line = if asks {
        s.need().to_string()
    } else {
        match last_of(root, s) {
            Last::Said(t) if !t.is_empty() => t,
            Last::Stopped => return None,
            _ => "Finished".into(),
        }
    };
    Some(Alert { title: s.title(), line, asks, file: None })
}

// -- Encender, apagar y contarlo ------------------------------------------------

struct Shared {
    /// Evento para parar el hilo en marcha.
    stop: Option<isize>,
    /// Sube al encender y al apagar: lo que diga un hilo viejo no cuenta.
    turn: u32,
    status: Status,
    alert: Option<Alert>,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared { stop: None, turn: 0, status: Status::Idle, alert: None });

/// Donde guarda sus cosas Claude Code.
fn root() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".claude")))
}

/// ¿Se ha usado Claude Code en este PC?
pub fn found() -> bool {
    root().is_some_and(|r| r.join("sessions").is_dir())
}

/// Enciende o apaga los avisos; apagados no queda ni el hilo.
pub fn set_enabled(on: bool) {
    let mut s = lock(&SHARED);
    if on == s.stop.is_some() {
        return;
    }
    s.turn += 1;
    (s.status, s.alert) = (Status::Idle, None);
    if on {
        // SAFETY: evento sin nombre; lo cierra el hilo al acabar.
        let Ok(ev) = (unsafe { CreateEventW(None, true, false, None) }) else { return };
        let (ev, turn) = (ev.0 as isize, s.turn);
        s.stop = Some(ev);
        let ok = std::thread::Builder::new().name("rg-claude".into()).spawn(move || {
            // SAFETY: el evento es de este hilo, que lo cierra al salir del
            // bucle (`run` solo vuelve antes de tiempo si no hay qué vigilar).
            unsafe { run(HANDLE(ev as _), turn) };
            // Mientras siga apuntado, `set_enabled` puede usarlo: se espera.
            // SAFETY: como arriba.
            unsafe {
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

pub fn enabled() -> bool {
    lock(&SHARED).stop.is_some()
}

/// Cómo están las sesiones y, una sola vez, el aviso que haya.
pub fn take() -> (Status, Option<Alert>) {
    let mut s = lock(&SHARED);
    (s.status, s.alert.take())
}

fn post() {
    let h = HWND_SEARCH.load(Ordering::Acquire);
    if h != 0 {
        // SAFETY: sin punteros; si la ventana ya no existe, solo falla.
        let _ = unsafe { PostMessageW(Some(HWND(h as _)), WM_CLAUDE, WPARAM(0), LPARAM(0)) };
    }
}

fn publish(turn: u32, status: Status, alert: Option<Alert>) {
    let mut s = lock(&SHARED);
    if s.turn != turn || (s.status == status && alert.is_none()) {
        return;
    }
    s.status = status;
    s.alert = alert.or_else(|| s.alert.take());
    drop(s);
    post();
}

// -- El hilo --------------------------------------------------------------------

/// El proceso de la sesión, si sigue vivo: un cierre brusco deja su archivo.
unsafe fn process(s: &Session) -> Option<Owned<HANDLE>> {
    let h = Owned::new(OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, s.pid).ok()?);
    let (mut born, mut x, mut y, mut z) = <(FILETIME, FILETIME, FILETIME, FILETIME)>::default();
    let same = s.born.is_none_or(|b| {
        GetProcessTimes(*h, &raw mut born, &raw mut x, &raw mut y, &raw mut z).is_ok()
            && b == u64::from(born.dwHighDateTime) << 32 | u64::from(born.dwLowDateTime)
    });
    (same && WaitForSingleObject(*h, 0) == WAIT_TIMEOUT).then_some(h)
}

/// Lee las sesiones. `true` si alguna estaba a medio escribir: se da la de antes.
fn read_all(dir: &Path, seen: &mut HashMap<PathBuf, Session>) -> bool {
    let mut torn = false;
    let mut now = HashMap::new();
    for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
        // Al lado hay claves (`.key`): esas ni se abren.
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let v = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if let Some(v) = v {
            if let Some(s) = Session::from_json(&v) {
                now.insert(path, s);
            }
        } else {
            torn = true;
            if let Some(old) = seen.remove(&path) {
                now.insert(path, old);
            }
        }
    }
    *seen = now;
    torn
}

/// Vigila la carpeta hasta que se señala `stop`.
unsafe fn run(stop: HANDLE, turn: u32) {
    let Some(root) = root() else { return };
    let dir = root.join("sessions");
    let Ok(folder) = CreateFileW(
        &HSTRING::from(dir.as_path()),
        FILE_LIST_DIRECTORY.0,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        None,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
        None,
    ) else {
        crate::log::line("claude: no sessions folder to watch");
        return;
    };
    let folder = Owned::new(folder);
    let Ok(wake) = CreateEventW(None, true, false, None) else { return };
    let wake = Owned::new(wake);
    // Solo importa que algo cambió, no qué: si se desborda, da igual. Alineado
    // a 4 bytes, como pide la API.
    let mut buf = [0u32; 256];
    let mut seen = HashMap::new();
    let mut old: Option<Vec<Session>> = None;
    let mut tries = 0;
    loop {
        // Primero se pide el aviso y luego se lee: así no se pierde ninguno.
        let mut io = OVERLAPPED { hEvent: *wake, ..Default::default() };
        let what = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
        let bytes = std::mem::size_of_val(&buf) as u32;
        if ReadDirectoryChangesW(*folder, buf.as_mut_ptr().cast(), bytes, false, what, None, Some(&raw mut io), None).is_err() {
            crate::log::line("claude: cannot watch the sessions folder");
            publish(turn, Status::Idle, None);
            return;
        }
        tries = if read_all(&dir, &mut seen) { tries + 1 } else { 0 };
        let (mut alive, mut procs) = (Vec::new(), Vec::new());
        for s in seen.values() {
            if let Some(h) = process(s) {
                // Si cae trabajando, nadie lo escribe: se espera también a eso.
                if s.status != Status::Idle && procs.len() < 60 {
                    procs.push(h);
                }
                alive.push(s.clone());
            }
        }
        let status = alive.iter().map(|s| s.status).max().unwrap_or_default();
        // Lo que ya estaba así al encender no es noticia. Si coinciden
        // varias, gana la que espera al usuario.
        let news = old.as_deref().map_or_else(Vec::new, |o| changed(o, &alive));
        let news = news.iter().filter_map(|s| alert(&root, s)).max_by_key(|a| a.asks);
        publish(turn, status, news);
        old = Some(alive);

        let mut on = vec![stop, *wake];
        on.extend(procs.iter().map(|h| **h));
        let limit = if (1..=RETRIES).contains(&tries) { 2 * SETTLE_MS } else { INFINITE };
        let got = WaitForMultipleObjects(&on, false, limit);
        // `buf` e `io` no se tocan hasta que Windows ha acabado con ellos.
        let _ = CancelIoEx(*folder, Some(&raw const io));
        let mut n = 0;
        let _ = GetOverlappedResult(*folder, &raw const io, &raw mut n, true);
        // Un parón corto junta las escrituras seguidas (y sale si toca parar).
        if got == WAIT_OBJECT_0 || got == WAIT_FAILED || WaitForSingleObject(stop, SETTLE_MS) == WAIT_OBJECT_0 {
            return;
        }
        let _ = ResetEvent(*wake);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn session(id: &str, status: Status) -> Session {
        Session { id: id.into(), status, ..Session::default() }
    }

    #[test]
    fn reads_a_session_file() {
        let s = Session::from_json(&json!({
            "pid": 7, "sessionId": "ab-1", "cwd": "C:\\Work\\Site", "procStart": "134429813244954560",
            "status": "waiting", "waitingFor": "permission prompt"
        }));
        let s = s.unwrap_or_default();
        assert_eq!((s.pid, s.status, s.born), (7, Status::Waiting, Some(134_429_813_244_954_560)));
        assert_eq!((s.title().as_str(), s.need()), ("Claude in Site", "Needs your permission"));
        // Un estado nuevo que no se conozca no avisa de nada.
        let odd = Session::from_json(&json!({ "pid": 7, "sessionId": "x", "status": "dreaming" }));
        assert_eq!(odd.unwrap_or_default().status, Status::Idle);
        assert!(Session::from_json(&json!({ "status": "busy" })).is_none());
    }

    #[test]
    fn only_finishing_and_waiting_are_news() {
        use Status::{Busy, Idle, Waiting};
        let old = [session("a", Busy), session("b", Busy), session("c", Idle), session("d", Waiting), session("gone", Busy)];
        let new = [session("a", Idle), session("b", Waiting), session("c", Idle), session("d", Waiting), session("new", Idle)];
        let ids = |v: Vec<&Session>| v.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(changed(&old, &new)), ["a", "b"]);
        // Contestar a la pregunta no avisa; acabar después, sí.
        assert_eq!(changed(&[session("d", Waiting)], &[session("d", Busy)]).len(), 0);
        assert_eq!(ids(changed(&[session("d", Waiting)], &[session("d", Idle)])), ["d"]);
    }

    #[test]
    fn the_last_words_come_from_the_end() {
        let user = |t: &str| json!({ "type": "user", "message": { "role": "user", "content": t } }).to_string();
        let said = |t: &str| json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": t }] } }).to_string();
        let tool = json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "content": "x" }] } }).to_string();
        let side = json!({ "type": "assistant", "isSidechain": true, "message": { "content": [{ "type": "text", "text": "sub" }] } }).to_string();
        let other = json!({ "type": "system", "subtype": "stop_hook_summary" }).to_string();
        let all = |l: &[&str]| last_said(&l.join("\n"));
        assert_eq!(all(&[&user("hi"), &said("Done."), &tool, &side, &other]), Some(Last::Said("Done.".into())));
        assert_eq!(all(&[&said("old"), &user("next")]), Some(Last::Quiet));
        assert_eq!(all(&[&said("old"), &user("[Request interrupted by user]")]), Some(Last::Stopped));
        // Un trozo cortado por el principio no estorba.
        assert_eq!(all(&["ype\":\"assistant\"}", &other]), None);
    }

    #[test]
    fn markdown_becomes_one_plain_line() {
        assert_eq!(tidy("## Done\n\n**All** `ok`, see [ui.rs](src/ui.rs:3)  now\n"), "Done All ok, see ui.rs now");
        let long = tidy(&"a".repeat(500));
        assert!(long.ends_with('…') && long.chars().count() == LINE_CHARS + 1);
    }

    /// `cargo test real_sessions -- --ignored --nocapture`: para ver si una
    /// versión nueva de Claude Code cambió sus archivos.
    #[test]
    #[ignore = "lee las sesiones de verdad"]
    fn real_sessions() {
        let Some(root) = root() else { return };
        let mut seen = HashMap::new();
        read_all(&root.join("sessions"), &mut seen);
        for s in seen.values() {
            let t = std::time::Instant::now();
            let last = last_of(&root, s);
            // SAFETY: solo consulta el proceso.
            let alive = unsafe { process(s) }.is_some();
            println!("{:?} alive={alive} {} -> {last:?} ({:.1?})", s.status, s.title(), t.elapsed());
        }
    }

    #[test]
    fn a_session_id_cannot_leave_the_folder() {
        assert!(transcript(Path::new("C:\\none"), &session("..\\..\\secret", Status::Idle)).is_none());
    }
}
