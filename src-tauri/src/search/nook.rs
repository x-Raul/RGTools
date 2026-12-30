//! Las otras páginas del notch: **Nook** (música, temporizador y tareas) y
//! **Music** (música y letra), y la barra de pestañas de debajo.
//!
//! La música sale de `mixer_media`, en un hilo que solo existe con una de estas
//! páginas a la vista: Windows avisa de los cambios y aquí se guarda una copia.
//! El temporizador guarda su hora de fin, así que cerrado no gasta nada y
//! sobrevive a un reinicio.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use windows::core::{Interface, BOOL};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows_numerics::Vector2;

use super::cal::{self, Cal, Event};
use super::gcal::{self, Fail};
use super::lyrics::{self, Lyrics};
use super::notch::Pen;
use crate::audio::{Capture, Source, BANDS};
use crate::lock::lock;
use crate::mixer_media::{Media, Now};

/// Hay algo nuevo de la música o de la letra.
pub const WM_SONG: u32 = WM_APP + 20;
/// Llegó (o falló) el calendario de Google.
pub const WM_GOOGLE: u32 = WM_APP + 21;
/// Cada cuánto se vuelve a leer, como mucho, y solo al abrir la página.
const GOOGLE_AGE: Duration = Duration::from_secs(600);
/// Alto de Nook y Music, y del temporizador en grande.
const PAGE_H: f32 = 192.0;
const BIG_H: f32 = 168.0;
/// La barra de pestañas: aire por encima y alto.
pub const TABS_GAP: f32 = 10.0;
pub const TABS_H: f32 = 38.0;
const TAB_W: f32 = 48.0;
const TAB_ON_W: f32 = 106.0;
const TAB_PAD: f32 = 3.0;
/// Medio icono de pestaña, y el aire hasta su nombre.
const ICON_R: f32 = 7.0;
const ICON_GAP: f32 = 8.0;

const HI: u32 = 0x00f2_f2f5;
const LO: u32 = 0x008a_8a94;
const TRACK: u32 = 0x0036_363b;
const ORANGE: u32 = 0x00ff_b03a;
const BLUE: u32 = 0x007f_a8ff;

// Columnas (DIP, desde la izquierda de la píldora).
const PAD: f32 = 26.0;
const ART: f32 = 68.0;
const TIMER_X: (f32, f32) = (324.0, 452.0);
const TODO_X: (f32, f32) = (488.0, 654.0);
const LYRICS_X: (f32, f32) = (346.0, 654.0);
const BAR_Y: f32 = 119.0;
const CTL_Y: f32 = 156.0;
const TODO_Y: f32 = 58.0;
const TODO_H: f32 = 29.0;
const TODO_ROWS: usize = 3;
const LINE_H: f32 = 33.0;
const PRESETS: [u32; 4] = [5, 15, 25, 45];
const MAX_MIN: u32 = 24 * 60;

const TABS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Search,
    Nook,
    Music,
    Calendar,
}

impl Page {
    pub const ALL: [Self; TABS] = [Self::Search, Self::Nook, Self::Music, Self::Calendar];

    pub fn index(self) -> usize {
        self as usize
    }

    /// La siguiente de las que se ven (o la anterior).
    pub fn step(self, back: bool) -> Self {
        let on = shown();
        let d = |k: usize| if back { TABS - k } else { k };
        (1..TABS).map(|k| Self::ALL[(self.index() + d(k)) % TABS]).find(|p| on[p.index()]).unwrap_or(self)
    }

    /// La número `n` (desde 0) de las que se ven, de izquierda a derecha.
    pub fn nth(n: usize) -> Option<Self> {
        let on = shown();
        Self::ALL.into_iter().filter(|p| on[p.index()]).nth(n)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Search => "Search",
            Self::Nook => "RGok",
            Self::Music => "Music",
            Self::Calendar => "Calendar",
        }
    }
}

static NO_MUSIC: AtomicBool = AtomicBool::new(false);
static NO_CALENDAR: AtomicBool = AtomicBool::new(false);

/// Qué pestañas se ven, además de Search y `RGok` (de los ajustes).
pub fn set_tabs(music: bool, calendar: bool) {
    NO_MUSIC.store(!music, Ordering::Relaxed);
    NO_CALENDAR.store(!calendar, Ordering::Relaxed);
}

type Shown = [bool; TABS];

fn shown() -> Shown {
    [true, true, !NO_MUSIC.load(Ordering::Relaxed), !NO_CALENDAR.load(Ordering::Relaxed)]
}

/// Dónde va cada pestaña (de x0 a x1), centradas en `cx`. Las quitadas no
/// ocupan nada.
fn tab_spans(cx: f32, on: Page, shown: Shown) -> [(f32, f32); TABS] {
    let wide = |p: Page| match () {
        () if !shown[p.index()] => 0.0,
        () if p == on => TAB_ON_W,
        () => TAB_W,
    };
    let mut x = cx - Page::ALL.into_iter().map(wide).sum::<f32>() / 2.0;
    Page::ALL.map(|p| {
        let x0 = x;
        x += wide(p);
        (x0, x)
    })
}

/// Entre las pestañas `from` y `on` (`k` de 0 a 1): dónde va cada una y el
/// resaltado, que se desliza de una a otra.
fn sliding(cx: f32, from: Page, on: Page, k: f32, shown: Shown) -> ([(f32, f32); TABS], (f32, f32)) {
    let (a, b) = (tab_spans(cx, from, shown), tab_spans(cx, on, shown));
    let mix = |p: (f32, f32), q: (f32, f32)| (p.0 + (q.0 - p.0) * k, p.1 + (q.1 - p.1) * k);
    let spans = std::array::from_fn(|i| mix(a[i], b[i]));
    (spans, mix(a[from.index()], b[on.index()]))
}

/// El centro del icono en la pestaña abierta, para que él y su nombre (que
/// ocupa `name`) queden centrados.
fn icon_x(name: f32) -> f32 {
    (TAB_ON_W - (2.0 * ICON_R + ICON_GAP + name)) / 2.0 + ICON_R
}

/// La pestaña en `x`, `y`; `y` desde el borde de arriba de la barra.
pub fn tab_at(cx: f32, on: Page, x: f32, y: f32) -> Option<Page> {
    let i = tab_spans(cx, on, shown()).iter().position(|(a, b)| x >= *a && x < *b)?;
    (0.0..TABS_H).contains(&y).then(|| Page::ALL[i])
}

// -- Temporizador -------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Clock {
    Idle,
    /// Hora de fin (ms desde 1970).
    Running(u64),
    /// Lo que quedaba (ms).
    Paused(u64),
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Timer {
    /// Lo elegido (s).
    pub secs: u32,
    pub clock: Clock,
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Timer {
    pub fn left(&self, now: u64) -> u64 {
        match self.clock {
            Clock::Idle => u64::from(self.secs) * 1000,
            Clock::Running(end) => end.saturating_sub(now),
            Clock::Paused(left) => left,
            Clock::Done => 0,
        }
    }

    pub fn start(&mut self, secs: u32, now: u64) {
        self.secs = secs.clamp(1, MAX_MIN * 60);
        self.clock = Clock::Running(now + u64::from(self.secs) * 1000);
    }

    fn toggle(&mut self, now: u64) {
        self.clock = match self.clock {
            Clock::Running(end) => Clock::Paused(end.saturating_sub(now)),
            Clock::Paused(left) => Clock::Running(now + left),
            Clock::Idle | Clock::Done => Clock::Running(now + u64::from(self.secs) * 1000),
        };
    }

    /// Minutos arriba o abajo con la rueda, solo parado.
    fn nudge(&mut self, up: bool) {
        if matches!(self.clock, Clock::Idle | Clock::Done) {
            let m = (self.secs / 60).max(1);
            self.secs = (if up { m + 1 } else { m - 1 }).clamp(1, MAX_MIN) * 60;
            self.clock = Clock::Idle;
        }
    }
}

/// 65000 → "1:05". Hacia arriba: enseña 0:00 solo al acabar.
fn digits(ms: u64) -> String {
    let s = ms.div_ceil(1000);
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

// -- Lo que se guarda ---------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Debug)]
struct Todo {
    text: String,
    done: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct Store {
    timer: Timer,
    /// Para qué es el temporizador ("Coffee"); vacío, sin nombre.
    label: String,
    todos: Vec<Todo>,
    events: Vec<Event>,
    /// Pedir la letra a LRCLIB.
    lyrics: bool,
}

impl Store {
    /// Un temporizador que acabó con la app cerrada ya no suena.
    fn from_json(v: &Value, now: u64) -> Self {
        let t = &v["timer"];
        let secs = t["secs"].as_u64().and_then(|s| u32::try_from(s).ok()).filter(|s| (1..=MAX_MIN * 60).contains(s)).unwrap_or(25 * 60);
        let clock = match (t["end"].as_u64(), t["left"].as_u64()) {
            (Some(end), _) if end > now => Clock::Running(end),
            (None, Some(left)) if left > 0 => Clock::Paused(left),
            _ => Clock::Idle,
        };
        let todos = v["todos"].as_array().map_or_default(|a| {
            a.iter().filter_map(|x| Some(Todo { text: x["text"].as_str()?.to_string(), done: x["done"].as_bool().unwrap_or(false) })).collect()
        });
        let label = t["label"].as_str().unwrap_or_default().to_string();
        Self { timer: Timer { secs, clock }, label, todos, events: cal::from_json(&v["events"]), lyrics: v["lyrics"].as_bool().unwrap_or(false) }
    }

    fn to_json(&self) -> Value {
        let mut t = json!({ "secs": self.timer.secs, "label": self.label });
        match self.timer.clock {
            Clock::Running(end) => t["end"] = json!(end),
            Clock::Paused(left) => t["left"] = json!(left),
            Clock::Idle | Clock::Done => {}
        }
        let todos: Vec<Value> = self.todos.iter().map(|t| json!({ "text": t.text, "done": t.done })).collect();
        json!({ "timer": t, "todos": todos, "events": cal::to_json(&self.events), "lyrics": self.lyrics })
    }

    fn file() -> Option<PathBuf> {
        #[cfg(debug_assertions)]
        if let Some(p) = std::env::var_os("MUSICRG_NOOK_FILE") {
            return Some(p.into());
        }
        crate::settings::local_dir().map(|d| d.join("rgok.json"))
    }

    fn load() -> Self {
        let v = Self::file().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok());
        Self::from_json(&v.unwrap_or(Value::Null), now_ms())
    }

    /// Primero a un archivo aparte: a medias nunca queda el bueno.
    fn save(&self) {
        let Some(p) = Self::file() else { return };
        let tmp = p.with_extension("json.tmp");
        let ok = std::fs::write(&tmp, self.to_json().to_string()).and_then(|()| std::fs::rename(&tmp, &p));
        if let Err(e) = ok {
            crate::log::line(&format!("rgok: could not save: {e}"));
        }
    }
}

// -- La música, en su hilo ------------------------------------------------------

enum Order {
    Refresh,
    Poll,
    Toggle,
    Next,
    Prev,
    Shuffle,
    Seek(f64),
    Mute,
    Volume(i32),
}

/// Píxeles BGRA y su lado; vacía si la canción no tiene.
type Cover = (Vec<u8>, u32);

/// Copia de lo que suena, para pintar.
#[derive(Clone, Default)]
struct Song {
    now: Now,
    /// Carátula, si cambió; la ventana se la lleva.
    art: Option<Cover>,
    muted: bool,
}

type SongSlot = Arc<Mutex<Option<Song>>>;

fn post(h: isize) {
    // SAFETY: sin punteros; si la ventana ya no existe, solo falla.
    let _ = unsafe { PostMessageW(Some(HWND(h as _)), WM_SONG, WPARAM(0), LPARAM(0)) };
}

unsafe fn master() -> Option<IAudioEndpointVolume> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?.Activate(CLSCTX_ALL, None).ok()
}

/// Volumen de Windows: `steps` pasos, o silencio con `None`.
unsafe fn volume(steps: Option<i32>) {
    let Some(v) = master() else { return };
    let Some(n) = steps else {
        let on = v.GetMute().is_ok_and(BOOL::as_bool);
        let _ = v.SetMute(!on, std::ptr::null());
        return;
    };
    for _ in 0..n.unsigned_abs().min(10) {
        let _ = if n > 0 { v.VolumeStepUp(std::ptr::null()) } else { v.VolumeStepDown(std::ptr::null()) };
    }
    if n > 0 {
        let _ = v.SetMute(false, std::ptr::null());
    }
}

/// Solo en desarrollo: `MUSICRG_NOOK_SONG=<carátula>` finge una canción.
#[cfg(debug_assertions)]
fn demo_song() -> Option<(Now, Option<Vec<u8>>)> {
    let art = std::fs::read(std::env::var_os("MUSICRG_NOOK_SONG")?).ok();
    let now = Now {
        title: "Night Drive (demo)".into(),
        artist: "Test artist".into(),
        art_key: "demo".into(),
        playing: true,
        position: 69.0,
        duration: 167.0,
        at: Some(Instant::now()),
        can_prev: true,
        can_next: true,
        can_play: true,
        can_seek: true,
        shuffle: Some(false),
        ..Now::default()
    };
    Some((now, art))
}

/// Vive hasta que se suelta el otro extremo del canal (al cerrar el notch).
fn song_thread(h: isize, px: u32, slot: &SongSlot, rx: &std::sync::mpsc::Receiver<Order>) {
    // SAFETY: hilo nuevo y propio; COM queda iniciado para toda su vida.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    #[cfg(debug_assertions)]
    if let Some((now, art)) = demo_song() {
        let art = (art.and_then(|b| crate::art::decode_bytes(&b, px)).unwrap_or_default(), px);
        *lock(slot) = Some(Song { now, art: Some(art), muted: false });
        post(h);
        while rx.recv().is_ok() {}
        return;
    }
    let Some(mut m) = Media::new(HWND(h as _)) else { return };
    let mut key: Option<String> = None;
    let mut order = Order::Refresh;
    loop {
        match order {
            Order::Refresh => m.refresh(),
            Order::Poll => m.poll(&|_| false),
            Order::Toggle => m.toggle(),
            Order::Next => m.next(),
            Order::Prev => m.prev(),
            Order::Shuffle => m.shuffle(),
            Order::Seek(f) => {
                m.seek(f);
            }
            // SAFETY: COM iniciado en este hilo; objetos locales.
            Order::Mute => unsafe { volume(None) },
            // SAFETY: igual.
            Order::Volume(n) => unsafe { volume(Some(n)) },
        }
        if !matches!(order, Order::Poll) {
            let art = (key.as_deref() != Some(&m.now.art_key)).then(|| {
                key = Some(m.now.art_key.clone());
                (m.art.as_deref().and_then(|b| crate::art::decode_bytes(b, px)).unwrap_or_default(), px)
            });
            // SAFETY: COM iniciado en este hilo; objetos locales.
            let muted = unsafe { master().and_then(|v| v.GetMute().ok()) }.is_some_and(BOOL::as_bool);
            let mut s = lock(slot);
            // Si la ventana aún no recogió una carátula, no se pierde.
            let art = art.or_else(|| s.take().and_then(|old| old.art));
            *s = Some(Song { now: m.now.clone(), art, muted });
            drop(s);
            post(h);
        }
        let Ok(next) = rx.recv() else { return };
        order = next;
    }
}

enum Words {
    Off,
    Loading,
    Missing,
    Got(Lyrics),
}

type WordsSlot = Arc<Mutex<Option<(String, Option<Lyrics>)>>>;

// -- Las páginas ----------------------------------------------------------------

/// Lo que se puede pulsar.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Shuffle,
    Prev,
    Play,
    Next,
    Mute,
    /// La línea de tiempo, en esta fracción.
    Seek(f32),
    TimerToggle,
    TimerReset,
    /// El temporizador en grande, volver, y dejar solo la cuenta atrás.
    Big,
    Back,
    Focus,
    Cal(cal::Hit),
    Preset(u32),
    Check(usize),
    Remove(usize),
    LyricsOn,
    LyricsOff,
}

pub struct Fmts {
    pub title: IDWriteTextFormat,
    pub body: IDWriteTextFormat,
    pub small: IDWriteTextFormat,
    small_r: IDWriteTextFormat,
    pub small_c: IDWriteTextFormat,
    pub head: IDWriteTextFormat,
    pub head_c: IDWriteTextFormat,
    head_r: IDWriteTextFormat,
    huge: IDWriteTextFormat,
    clock: IDWriteTextFormat,
    clock_s: IDWriteTextFormat,
    line: IDWriteTextFormat,
}

type GoogleSlot = Arc<Mutex<Option<(u32, Result<Option<Vec<Event>>, Fail>)>>>;

/// Lo último que se supo del calendario de Google.
#[derive(Default)]
struct Google {
    slot: GoogleSlot,
    /// Qué petición es la última: las anteriores ya no cuentan.
    turn: u32,
    asked: Option<Instant>,
    note: &'static str,
}

pub struct Nook {
    hwnd: isize,
    store: Store,
    song: Song,
    slot: SongSlot,
    tx: Option<Sender<Order>>,
    capture: Capture,
    bars: [f32; 6],
    art: Option<ID2D1Bitmap>,
    /// La misma a un tercio, para el dock.
    art_small: Option<ID2D1Bitmap>,
    tint: u32,
    words: Words,
    /// Canción de la letra que hay (o se está pidiendo).
    words_of: String,
    words_slot: WordsSlot,
    /// Línea en el centro, camino de la que se canta.
    line: f32,
    /// Cuánto se ha apartado el reproductor para la letra (de 0 a 1).
    split: f32,
    pub draft: String,
    cal: Cal,
    google: Google,
    /// El temporizador ocupa toda la página.
    pub big: bool,
    /// Al cerrar, queda la cuenta atrás en una píldora.
    focus: bool,
    todo_top: usize,
    hover: Option<Hit>,
    /// El ratón está en la columna de la derecha.
    over_words: bool,
    fmts: Fmts,
    /// Lo que ocupa el nombre de cada pestaña.
    names: [f32; TABS],
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

fn v(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

/// La imagen (BGRA, de lado `px`) a un tercio, promediando: reducirla al pintar
/// la dejaría dentada.
fn third(b: &[u8], px: u32) -> Cover {
    let (from, to) = (px as usize, px as usize / 3);
    if b.len() < from * from * 4 {
        return (Vec::new(), 0);
    }
    let mut out = Vec::with_capacity(to * to * 4);
    for i in 0..to * to * 4 {
        let (x, y, c) = (i / 4 % to * 3, i / 4 / to * 3, i % 4);
        let sum: u32 = (0..9).map(|k| u32::from(b[((y + k / 3) * from + x + k % 3) * 4 + c])).sum();
        out.push((sum / 9) as u8);
    }
    (out, to as u32)
}

fn mix(a: f32, b: f32, k: f32) -> f32 {
    a + (b - a) * k
}

/// Dónde va la música. En Music, `words` dice cuánto sitio ocupa la letra: sin
/// ella (0), el reproductor llena la página.
#[derive(Clone, Copy)]
struct Deck {
    x: (f32, f32),
    /// La línea de tiempo; en Music deja sitio a los tiempos.
    bar: (f32, f32),
    /// Entre dónde se reparten los mandos.
    ctl: (f32, f32),
}

impl Deck {
    fn new(page: Page, words: f32) -> Self {
        if page != Page::Music {
            let x = (PAD, 288.0);
            return Self { x, bar: x, ctl: x };
        }
        let x = (PAD, mix(LYRICS_X.1, 300.0, words));
        Self { x, bar: (x.0 + 40.0, x.1 - 46.0), ctl: (mix(200.0, PAD, words), mix(480.0, 300.0, words)) }
    }

    /// El centro de cada uno de los cinco mandos.
    fn knob(&self, i: usize) -> f32 {
        let (a, b) = self.ctl;
        a + 14.0 + (b - a - 28.0) * i as f32 / 4.0
    }
}

fn preset_rect(i: usize) -> D2D_RECT_F {
    let step = (TIMER_X.1 - TIMER_X.0 + 5.0) / PRESETS.len() as f32;
    let x = TIMER_X.0 + i as f32 * step;
    rect(x, 128.0, x + step - 5.0, 150.0)
}

const TIMER_BTN: (f32, f32) = (TIMER_X.1 - 19.0, 85.0);
// El temporizador en grande: centro y radio de cada botón.
const BIG_Y: f32 = BIG_H / 2.0;
const BIG_BACK: (f32, f32) = (49.0, 21.0);
const BIG_PLAY: (f32, f32) = (113.0, 34.0);
const BIG_STOP: (f32, f32) = (186.0, 31.0);
const BIG_FOCUS: D2D_RECT_F = D2D_RECT_F { left: 226.0, top: BIG_Y - 29.0, right: 342.0, bottom: BIG_Y + 29.0 };
/// Buscar la letra fuera: en la fila de los mandos, a la derecha.
const LYRICS_BTN: D2D_RECT_F = D2D_RECT_F { left: 538.0, top: CTL_Y - 13.0, right: LYRICS_X.1, bottom: CTL_Y + 13.0 };

fn inside(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub unsafe fn text(p: &Pen, s: &str, f: &IDWriteTextFormat, r: D2D_RECT_F, c: u32, a: f32) {
    let wide: Vec<u16> = s.encode_utf16().collect();
    p.rt.DrawText(&wide, f, &raw const r, p.ink(c, a), D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
}

/// Lo que ocupa `s` en una línea.
unsafe fn wide(dw: &IDWriteFactory, s: &str, f: &IDWriteTextFormat) -> f32 {
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut m = DWRITE_TEXT_METRICS::default();
    if let Ok(l) = dw.CreateTextLayout(&w, f, 400.0, 30.0) {
        let _ = l.GetMetrics(&raw mut m);
    }
    m.width
}

impl Nook {
    pub unsafe fn new(hwnd: HWND, dw: &IDWriteFactory) -> Option<Self> {
        let family = super::ui::family(dw)?;
        let f = |size, weight, align| super::ui::text_format(dw, &family, size, weight, align);
        let (l, c) = (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_CENTER);
        let (n, b) = (DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD);
        let small = f(12.0, n, l)?;
        let names = Page::ALL.map(|p| wide(dw, p.label(), &small));
        Some(Self {
            names,
            hwnd: hwnd.0 as isize,
            store: Store::load(),
            song: Song::default(),
            slot: Arc::default(),
            tx: None,
            capture: Capture::default(),
            bars: [0.0; 6],
            art: None,
            art_small: None,
            tint: HI,
            words: Words::Off,
            words_of: String::new(),
            words_slot: Arc::default(),
            line: 0.0,
            split: 0.0,
            draft: String::new(),
            cal: Cal::new(),
            google: Google::default(),
            big: false,
            focus: false,
            todo_top: 0,
            hover: None,
            over_words: false,
            fmts: Fmts {
                title: f(16.0, b, l)?,
                body: f(13.0, n, l)?,
                small,
                small_r: f(12.0, n, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                small_c: f(12.0, b, c)?,
                head: f(14.5, b, l)?,
                head_c: f(14.0, b, c)?,
                head_r: f(16.0, b, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                huge: f(62.0, b, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                clock: f(30.0, b, l)?,
                clock_s: f(21.0, b, l)?,
                line: f(16.0, b, l)?,
            },
        })
    }

    /// Se ve una de estas páginas: arranca lo que haga falta.
    pub fn wake(&mut self, page: Page, scale: f32) {
        self.hover = None;
        self.draft.clear();
        if matches!(self.words, Words::Missing) {
            self.words_of.clear(); // Quizá falló la red: se vuelve a mirar.
        }
        if page == Page::Calendar {
            // Ni música ni letra: el calendario no las enseña.
            self.sleep();
            self.cal.open();
            self.ask_google();
            return;
        }
        self.follow(scale);
        self.ask_words(page);
        self.listen(page);
    }

    /// Sigue lo que suena, si no se seguía ya.
    pub fn follow(&mut self, scale: f32) {
        if self.tx.is_none() {
            let (tx, rx) = channel();
            let (h, slot, px) = (self.hwnd, Arc::clone(&self.slot), (ART * scale).round() as u32);
            let _ = std::thread::Builder::new().name("rg-nook-media".into()).spawn(move || song_thread(h, px, &slot, &rx));
            self.tx = Some(tx);
        }
    }

    /// En el dock, a la vista o tapado por algo a pantalla completa: las barras
    /// solo escuchan si se ven.
    pub fn listen_dock(&mut self, seen: bool) {
        if seen && self.song.now.playing {
            self.capture.start(Source::Output);
        } else {
            self.capture.stop();
            self.bars = [0.0; 6];
        }
    }

    /// Hay una canción que enseñar en el dock, y si está sonando.
    pub fn on_air(&self) -> (bool, bool) {
        (!self.song.now.title.is_empty(), self.song.now.playing)
    }

    /// Cerrado con el dock puesto: se sigue la música, pero nada más.
    pub fn doze(&mut self) {
        self.hover = None;
        self.draft.clear();
    }

    /// Pide el calendario de Google, si hay uno puesto y toca.
    fn ask_google(&mut self) {
        let g = &mut self.google;
        if !gcal::take_changed() && g.asked.is_some_and(|t| t.elapsed() < GOOGLE_AGE) {
            return;
        }
        g.turn += 1;
        g.asked = Some(Instant::now());
        g.note = if gcal::connected() { "Syncing with Google…" } else { "" };
        let (h, slot, turn) = (self.hwnd, Arc::clone(&g.slot), g.turn);
        let _ = std::thread::Builder::new().name("rg-gcal".into()).spawn(move || {
            *lock(&slot) = Some((turn, gcal::fetch()));
            // SAFETY: solo se manda un mensaje; si la ventana ya no está, falla.
            let _ = unsafe { PostMessageW(Some(HWND(h as _)), WM_GOOGLE, WPARAM(0), LPARAM(0)) };
        });
    }

    /// Llegó la respuesta (`WM_GOOGLE`).
    pub fn on_google(&mut self) {
        let Some((turn, got)) = lock(&self.google.slot).take() else { return };
        if turn != self.google.turn {
            return;
        }
        self.google.note = match got {
            Ok(new) => {
                self.hover = None;
                cal::replace_remote(&mut self.store.events, new.unwrap_or_default());
                ""
            }
            // Se queda lo que hubiera, y se reintenta al volver a abrir.
            Err(f) => {
                self.google.asked = None;
                if f == Fail::Refused { "Google refused the address" } else { "Google Calendar offline" }
            }
        };
    }

    /// Cerrado o en el buscador: fuera el hilo, la escucha y la carátula.
    pub fn sleep(&mut self) {
        self.tx = None;
        self.capture.stop();
        self.bars = [0.0; 6];
        (self.art, self.art_small) = (None, None);
        self.hover = None;
        self.draft.clear();
        *lock(&self.slot) = None;
    }

    /// Escucha la música solo si se ven sus barras.
    pub fn listen(&self, page: Page) {
        // El temporizador en grande no enseña barras.
        let bars = page == Page::Music || page == Page::Nook && !self.big;
        if bars && self.song.now.playing {
            self.capture.start(Source::Output);
        } else {
            self.capture.stop();
        }
    }

    fn order(&self, o: Order) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(o);
        }
    }

    pub fn refresh(&self) {
        self.order(Order::Refresh);
    }

    pub fn poll(&self) {
        self.order(Order::Poll);
    }

    pub fn play_pause(&self) {
        self.order(Order::Toggle);
    }

    /// Llegó algo de la música o la letra (`WM_SONG`).
    pub unsafe fn on_song(&mut self, page: Page, rt: &ID2D1DCRenderTarget) {
        let got = lock(&self.slot).take();
        if let Some(mut s) = got {
            if let Some((b, px)) = s.art.take() {
                self.tint = crate::art::song_color(&b).unwrap_or(HI);
                let make = |b: &[u8], px: u32| {
                    if b.is_empty() {
                        return None;
                    }
                    let props = D2D1_BITMAP_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                        dpiX: 96.0,
                        dpiY: 96.0,
                    };
                    rt.CreateBitmap(D2D_SIZE_U { width: px, height: px }, Some(b.as_ptr().cast()), px * 4, &raw const props).ok()
                };
                self.art = make(&b, px);
                let (b, px) = third(&b, px);
                self.art_small = make(&b, px);
            }
            self.song = s;
            self.ask_words(page);
            self.listen(page);
        }
        let words = lock(&self.words_slot).take();
        if let Some((of, got)) = words {
            if of == self.words_of {
                self.words = got.map_or(Words::Missing, Words::Got);
                self.line = self.sung();
            }
        }
    }

    /// Pide la letra de lo que suena si toca y no se pidió ya: a la página del
    /// reproductor si es Apple Music y, si no la tiene, a LRCLIB si se encendió.
    fn ask_words(&mut self, page: Page) {
        let n = &self.song.now;
        let own = n.own && crate::media::OWN_FROM_PAGE.load(Ordering::Relaxed);
        let online = self.store.lyrics;
        if n.title.is_empty() || !(own || online) {
            self.words = Words::Off;
            self.words_of.clear();
            return;
        }
        let of = format!("{}\n{}\n{own} {online}", n.title, n.artist);
        if page != Page::Music || of == self.words_of {
            return;
        }
        self.words_of.clone_from(&of);
        self.words = Words::Loading;
        self.line = 0.0;
        let (title, artist, dur, slot, h) = (n.title.clone(), n.artist.clone(), n.duration, Arc::clone(&self.words_slot), self.hwnd);
        let _ = std::thread::Builder::new().name("rg-lyrics".into()).spawn(move || {
            let page = if own { crate::media::page_lyrics(&title).map(Lyrics::from_page) } else { None };
            let got = page.or_else(|| if online { lyrics::fetch(&title, &artist, dur) } else { None });
            *lock(&slot) = Some((of, got.filter(|l| !l.lines.is_empty()).map(Lyrics::wrapped)));
            post(h);
        });
    }

    /// Cuánto sitio le toca a la letra. Mientras se busca, el que ya tenía: así
    /// el reproductor no va y viene al cambiar de canción.
    fn split_to(&self) -> f32 {
        match self.words {
            Words::Got(_) => 1.0,
            Words::Loading => self.split.round(),
            Words::Off | Words::Missing => 0.0,
        }
    }

    fn deck(&self, page: Page) -> Deck {
        Deck::new(page, self.split)
    }

    /// Se ofrece buscar la letra fuera (o dejar de hacerlo).
    fn offers(&self) -> bool {
        !self.song.now.title.is_empty() && matches!(self.words, Words::Off | Words::Missing) && self.split < 0.01
    }

    /// La línea que se canta ahora (la que ya hay, si la letra no lleva tiempos).
    fn sung(&self) -> f32 {
        match &self.words {
            Words::Got(l) if l.synced => l.at(self.song.now.position_now() as f32) as f32,
            _ => self.line,
        }
    }

    /// Cada cuánto hay que repintar (ms), si algo se mueve.
    /// Lo que falta para que cambie la cuenta atrás (ms): se repinta una vez
    /// por segundo, justo entonces. Parada, nunca.
    pub fn next_digit(&self) -> Option<u32> {
        let left = self.due()?;
        Some((left.saturating_sub(1) % 1000 + 1) as u32)
    }

    pub fn pace(&self, page: Page, still: bool) -> Option<u32> {
        match page {
            Page::Search | Page::Calendar => None,
            // Los dígitos son lo único que se mueve.
            Page::Nook if self.big => self.next_digit(),
            Page::Music if (self.split_to() - self.split).abs() > 0.001 => Some(if still { 10 } else { 16 }),
            _ if self.song.now.playing => Some(if still { 500 } else { 33 }),
            Page::Nook => self.next_digit(),
            Page::Music => None,
        }
    }

    /// Un paso de las barras y de la letra.
    pub fn step(&mut self, still: bool) {
        let levels = self.capture.levels();
        for (i, b) in self.bars.iter_mut().enumerate() {
            let k = i * BANDS / 6;
            let to = if still || !self.song.now.playing { 0.0 } else { levels.get(k).max(levels.get(k + 1)).clamp(0.0, 1.0) };
            *b += (to - *b) * 0.5;
        }
        let to = self.split_to();
        self.split += (to - self.split) * if still || (to - self.split).abs() < 0.01 { 1.0 } else { 0.2 };
        let to = self.sung();
        let far = (to - self.line).abs() > 6.0;
        self.line += (to - self.line) * if still || far { 1.0 } else { 0.22 };
    }

    // -- Temporizador y tareas --

    /// Lo que falta para que suene (ms).
    pub fn due(&self) -> Option<u64> {
        matches!(self.store.timer.clock, Clock::Running(_)).then(|| self.store.timer.left(now_ms()))
    }

    pub fn height(&self, page: Page) -> f32 {
        match page {
            Page::Calendar => cal::H,
            Page::Nook if self.big => BIG_H,
            _ => PAGE_H,
        }
    }

    /// Cerrado, sigue a la vista la cuenta atrás.
    pub fn focusing(&self) -> bool {
        self.focus && matches!(self.store.timer.clock, Clock::Running(_) | Clock::Paused(_))
    }

    /// Flechas en el calendario.
    pub fn walk(&mut self, days: i32) {
        self.cal.walk(days);
    }

    pub fn start_timer(&mut self, secs: u32, label: String) {
        self.big = true;
        self.store.label = label;
        self.store.timer.start(secs, now_ms());
        self.store.save();
    }

    pub fn finish(&mut self) {
        self.store.timer.clock = Clock::Done;
        self.focus = false;
        self.store.save();
    }

    /// Intro: guarda la tarea o el evento que se está escribiendo.
    pub fn add(&mut self, page: Page) {
        let text = self.draft.trim().to_string();
        self.draft.clear();
        if text.is_empty() {
            return;
        }
        if page == Page::Calendar {
            self.cal.add(&text, &mut self.store.events);
            self.store.save();
        } else {
            self.store.todos.push(Todo { text, done: false });
            self.todo_top = self.store.todos.len().saturating_sub(TODO_ROWS);
            self.store.save();
        }
    }

    pub fn write(&mut self, s: &str) {
        let room = 200usize.saturating_sub(self.draft.chars().count());
        self.draft.extend(s.chars().filter(|c| !c.is_control()).take(room));
        if self.draft.trim().is_empty() {
            self.draft.clear();
        }
    }

    // -- Ratón --

    fn hit(&self, page: Page, x: f32, y: f32) -> Option<Hit> {
        if page == Page::Calendar {
            return self.cal.hit(&self.store.events, x, y).map(Hit::Cal);
        }
        if page == Page::Nook && self.big {
            let idle = matches!(self.store.timer.clock, Clock::Idle | Clock::Done);
            let near = |(cx, r): (f32, f32)| (x - cx).hypot(y - BIG_Y) <= r;
            return if near(BIG_BACK) {
                Some(Hit::Back)
            } else if near(BIG_PLAY) {
                Some(Hit::TimerToggle)
            } else if near(BIG_STOP) {
                Some(Hit::TimerReset)
            } else {
                (!idle && inside(&BIG_FOCUS, x, y)).then_some(Hit::Focus)
            };
        }
        let deck = self.deck(page);
        if page == Page::Music && self.offers() && inside(&LYRICS_BTN, x, y) {
            return Some(if self.store.lyrics { Hit::LyricsOff } else { Hit::LyricsOn });
        }
        if x < deck.x.1 + 8.0 {
            let (b0, b1) = deck.bar;
            if (y - BAR_Y).abs() < 10.0 && x >= b0 - 4.0 && x < b1 + 4.0 {
                return self.song.now.can_seek.then(|| Hit::Seek(((x - b0) / (b1 - b0)).clamp(0.0, 1.0)));
            }
            let i = (0..5).find(|i| (x - deck.knob(*i)).abs() < 20.0 && (y - CTL_Y).abs() < 19.0)?;
            let n = &self.song.now;
            return match i {
                0 => n.shuffle.map(|_| Hit::Shuffle),
                1 => n.can_prev.then_some(Hit::Prev),
                2 => n.can_play.then_some(Hit::Play),
                3 => n.can_next.then_some(Hit::Next),
                _ => Some(Hit::Mute),
            };
        }
        if page == Page::Music {
            // Solo se apaga lo que viene de fuera.
            let online = matches!(&self.words, Words::Got(l) if l.online);
            return (online && x > LYRICS_X.1 - 40.0 && y < 34.0).then_some(Hit::LyricsOff);
        }
        if x < TIMER_X.1 + 16.0 {
            if (x - TIMER_BTN.0).hypot(y - TIMER_BTN.1) < 21.0 {
                return Some(Hit::TimerToggle);
            }
            let idle = self.store.timer.clock == Clock::Idle;
            if !idle && x > TIMER_X.1 - 26.0 && y < 52.0 {
                return Some(Hit::TimerReset);
            }
            if x > TIMER_X.0 - 6.0 && (22.0..112.0).contains(&y) {
                return Some(Hit::Big);
            }
            if !idle {
                return None;
            }
            return PRESETS.iter().enumerate().find(|(i, _)| inside(&preset_rect(*i), x, y)).map(|(_, m)| Hit::Preset(*m));
        }
        let row = ((y - TODO_Y) / TODO_H).floor();
        if row < 0.0 || row >= TODO_ROWS as f32 {
            return None;
        }
        let i = self.todo_top + row as usize;
        (i < self.store.todos.len()).then_some(if x > TODO_X.1 - 18.0 { Hit::Remove(i) } else { Hit::Check(i) })
    }

    /// `true` si cambió lo que hay bajo el ratón.
    pub fn hover(&mut self, page: Page, at: Option<(f32, f32)>) -> bool {
        let hit = at.and_then(|(x, y)| self.hit(page, x, y));
        let over = page == Page::Music && at.is_some_and(|(x, _)| x > LYRICS_X.0);
        let changed = hit != self.hover || over != self.over_words;
        (self.hover, self.over_words) = (hit, over);
        changed
    }

    pub fn hot(&self) -> bool {
        self.hover.is_some()
    }

    pub fn click(&mut self, page: Page, x: f32, y: f32) {
        let Some(hit) = self.hit(page, x, y) else { return };
        match hit {
            Hit::Shuffle => self.order(Order::Shuffle),
            Hit::Prev => self.order(Order::Prev),
            Hit::Play => self.order(Order::Toggle),
            Hit::Next => self.order(Order::Next),
            Hit::Mute => self.order(Order::Mute),
            Hit::Seek(f) => {
                self.song.now.position = self.song.now.duration * f64::from(f);
                self.song.now.at = Some(Instant::now());
                self.order(Order::Seek(f64::from(f)));
                return;
            }
            Hit::TimerToggle => self.store.timer.toggle(now_ms()),
            Hit::TimerReset => {
                self.store.timer.clock = Clock::Idle;
                self.store.label.clear();
                (self.big, self.focus) = (false, false);
            }
            Hit::Big => self.big = true,
            Hit::Back => (self.big, self.focus) = (false, false),
            Hit::Focus => self.focus = true,
            Hit::Cal(h) => {
                self.cal.click(&mut self.store.events, h);
            }
            Hit::Preset(m) => self.store.timer.secs = m * 60,
            Hit::Check(i) => self.store.todos[i].done = !self.store.todos[i].done,
            Hit::Remove(i) => {
                self.store.todos.remove(i);
                self.todo_top = self.todo_top.min(self.store.todos.len().saturating_sub(TODO_ROWS));
            }
            Hit::LyricsOn | Hit::LyricsOff => self.store.lyrics = hit == Hit::LyricsOn,
        }
        if !matches!(hit, Hit::Shuffle | Hit::Prev | Hit::Play | Hit::Next | Hit::Mute | Hit::Big | Hit::Back | Hit::Focus | Hit::Cal(cal::Hit::Day(_) | cal::Hit::Month(_))) {
            self.store.save();
        }
        self.ask_words(page);
        self.hover = self.hit(page, x, y);
    }

    /// Rueda: volumen, minutos, tareas o letra sin tiempos, según la columna.
    pub fn wheel(&mut self, page: Page, x: f32, up: bool) {
        if page == Page::Calendar {
            self.cal.wheel(&self.store.events, x, up);
            return;
        }
        if page == Page::Nook && self.big {
            self.store.timer.nudge(up);
            self.store.save();
            return;
        }
        if x < self.deck(page).x.1 + 18.0 {
            self.order(Order::Volume(if up { 1 } else { -1 }));
        } else if page == Page::Music {
            if let Words::Got(l) = &self.words {
                if !l.synced {
                    let last = l.lines.len().saturating_sub(1) as f32;
                    self.line = (self.line + if up { -2.0 } else { 2.0 }).clamp(0.0, last);
                }
            }
        } else if x < TIMER_X.1 + 16.0 {
            self.store.timer.nudge(up);
            self.store.save();
        } else {
            let max = self.store.todos.len().saturating_sub(TODO_ROWS);
            self.todo_top = if up { self.todo_top.saturating_sub(1) } else { (self.todo_top + 1).min(max) };
        }
    }

    // -- Dibujo --

    fn face(&self, h: Hit, on: bool) -> (u32, f32) {
        match (on, self.hover == Some(h)) {
            (false, _) => (HI, 0.25),
            (_, true) => (0x00ff_ffff, 1.0),
            _ => (HI, 0.82),
        }
    }

    pub unsafe fn paint(&self, p: &Pen, dw: &IDWriteFactory, page: Page, caret: bool) {
        if page == Page::Calendar {
            let hover = if let Some(Hit::Cal(h)) = self.hover { Some(h) } else { None };
            self.cal.paint(p, &self.fmts, &self.store.events, hover, !self.draft.is_empty(), self.google.note);
            if !self.draft.is_empty() {
                self.paint_draft(p, dw, (PAD, 318.0), 279.0, caret);
            }
            return;
        }
        if page == Page::Nook && self.big {
            self.paint_big(p);
            return;
        }
        self.paint_music(p, page);
        let rule = |x: f32| p.rt.DrawLine(v(x, 28.0), v(x, PAGE_H - 28.0), p.ink(0x00ff_ffff, 0.1), 1.0, None);
        if page == Page::Music {
            if self.split > 0.01 {
                let x = mix(LYRICS_X.1 + 26.0, 322.0, self.split);
                p.rt.DrawLine(v(x, 28.0), v(x, PAGE_H - 28.0), p.ink(0x00ff_ffff, 0.1 * self.split), 1.0, None);
                self.paint_words(p, self.split * self.split);
            }
        } else {
            rule(306.0);
            self.paint_timer(p);
            rule(470.0);
            self.paint_todos(p, dw, caret);
        }
    }

    /// La carátula, en un cuadrado redondeado de lado `side`.
    unsafe fn paint_art(&self, p: &Pen, (x, y): (f32, f32), side: f32, rad: f32, a: f32) {
        let art = D2D1_ROUNDED_RECT { rect: rect(x, y, x + side, y + side), radiusX: rad, radiusY: rad };
        p.rt.FillRoundedRectangle(&raw const art, p.ink(0x0022_2227, a));
        let small = self.art_small.as_ref().filter(|_| side < ART / 2.0);
        let Some(b) = small.or(self.art.as_ref()) else {
            p.note((x + side / 2.0, y + side / 2.0), 1.5 * side / ART, LO);
            return;
        };
        // Llena el cuadrado como un pincel.
        if let Ok(brush) = p.rt.CreateBitmapBrush(b, None, None) {
            let k = side / b.GetSize().width.max(1.0);
            brush.SetTransform(&windows_numerics::Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y });
            brush.SetOpacity(a);
            if let Ok(brush) = brush.cast::<ID2D1Brush>() {
                p.rt.FillRoundedRectangle(&raw const art, &brush);
            }
        }
    }

    /// El dock, de `x0` a `x1` y con alto `h`: la carátula y las barras.
    pub unsafe fn paint_dock(&self, p: &Pen, (x0, x1): (f32, f32), h: f32, a: f32) {
        let side = h - 13.0;
        self.paint_art(p, (x0 + 9.0, (h - side) / 2.0), side, 6.0, a);
        for (i, b) in self.bars.iter().enumerate() {
            let (x, tall) = (x1 - 36.0 + i as f32 * 4.4, 0.3 + 7.5 * b);
            p.stroke((x, h / 2.0 - tall), (x, h / 2.0 + tall), 2.4, (self.tint, if self.song.now.playing { a } else { a * 0.5 }));
        }
    }

    unsafe fn paint_music(&self, p: &Pen, page: Page) {
        let n = &self.song.now;
        let deck = self.deck(page);
        let (x0, x1) = deck.x;
        self.paint_art(p, (x0, 26.0), ART, 15.0, 1.0);
        let (title, artist) = if n.title.is_empty() { ("Nothing playing", "Play something in any app") } else { (n.title.as_str(), n.artist.as_str()) };
        let tx = x0 + ART + 14.0;
        let room = if n.playing { x1 - 36.0 } else { x1 };
        text(p, title, &self.fmts.title, rect(tx, 37.0, room, 60.0), HI, 1.0);
        text(p, artist, &self.fmts.body, rect(tx, 61.0, room, 80.0), LO, 1.0);
        if n.playing {
            for (i, b) in self.bars.iter().enumerate() {
                let (x, h) = (x1 - 25.0 + i as f32 * 4.6, 1.5 + 9.0 * b);
                p.line(v(x, 60.0 - h), v(x, 60.0 + h), 2.2, self.tint);
            }
        }
        // La línea de tiempo.
        if page == Page::Music && n.duration > 0.0 {
            let pos = n.position_now();
            let r = |a: f32, b: f32| rect(a, BAR_Y - 8.0, b, BAR_Y + 10.0);
            text(p, &crate::mixer_media::clock(pos), &self.fmts.small, r(x0, x0 + 40.0), LO, 1.0);
            text(p, &format!("−{}", crate::mixer_media::clock(n.duration - pos)), &self.fmts.small_r, r(x1 - 46.0, x1), LO, 1.0);
        }
        let (x0, x1) = if n.duration > 0.0 { deck.bar } else { (x0, x1) };
        let bar = |to: f32, c: u32| {
            let r = D2D1_ROUNDED_RECT { rect: rect(x0, BAR_Y - 2.5, to, BAR_Y + 2.5), radiusX: 2.5, radiusY: 2.5 };
            p.rt.FillRoundedRectangle(&raw const r, p.ink(c, 1.0));
        };
        bar(x1, TRACK);
        if n.duration > 0.0 {
            let f = (n.position_now() / n.duration) as f32;
            let x = x0 + ((x1 - x0) * f).max(5.0);
            bar(x, self.tint);
            if matches!(self.hover, Some(Hit::Seek(_))) {
                let e = D2D1_ELLIPSE { point: v(x, BAR_Y), radiusX: 6.0, radiusY: 6.0 };
                p.rt.FillEllipse(&raw const e, p.ink(0x00ff_ffff, 1.0));
            }
        }
        // Los mandos.
        let at = |i: usize| (deck.knob(i), CTL_Y);
        let (c, a) = if n.shuffle == Some(true) { (self.tint, 1.0) } else { self.face(Hit::Shuffle, n.shuffle.is_some()) };
        p.shuffle(at(0), c, a);
        let (c, a) = self.face(Hit::Prev, n.can_prev);
        p.skip(at(1), -1.0, c, a);
        let (c, a) = self.face(Hit::Play, n.can_play);
        if page == Page::Music {
            let e = D2D1_ELLIPSE { point: v(deck.knob(2), CTL_Y), radiusX: 23.0, radiusY: 23.0 };
            p.rt.FillEllipse(&raw const e, p.ink(HI, if self.hover == Some(Hit::Play) { 0.16 } else { 0.09 }));
        }
        p.play(at(2), 1.35, n.playing, c, a);
        let (c, a) = self.face(Hit::Next, n.can_next);
        p.skip(at(3), 1.0, c, a);
        let (c, a) = self.face(Hit::Mute, true);
        p.speaker(at(4), self.song.muted, c, a);
        if page == Page::Music && self.offers() {
            // Encendido y sin letra, solo asoma con el ratón encima.
            let on = self.store.lyrics;
            let hot = matches!(self.hover, Some(Hit::LyricsOn | Hit::LyricsOff));
            if !on || self.over_words {
                let rr = D2D1_ROUNDED_RECT { rect: LYRICS_BTN, radiusX: 13.0, radiusY: 13.0 };
                p.rt.FillRoundedRectangle(&raw const rr, p.ink(HI, if hot { 0.18 } else { 0.08 }));
                let s = if on { "Stop using lrclib" } else { "Find lyrics" };
                text(p, s, &self.fmts.small_c, rect(LYRICS_BTN.left, CTL_Y - 8.5, LYRICS_BTN.right, CTL_Y + 12.0), if hot { HI } else { LO }, 1.0);
            }
            if hot && !on {
                // Antes de pulsar se sabe qué sale del PC.
                text(p, "Sends the title and", &self.fmts.small, rect(x0, CTL_Y - 16.0, deck.ctl.0, CTL_Y + 2.0), LO, 1.0);
                text(p, "artist to lrclib.net", &self.fmts.small, rect(x0, CTL_Y - 1.0, deck.ctl.0, CTL_Y + 17.0), LO, 1.0);
            }
        }
    }

    unsafe fn paint_timer(&self, p: &Pen) {
        let (x0, x1) = TIMER_X;
        let t = &self.store.timer;
        let done = t.clock == Clock::Done;
        p.stopwatch((x0 + 8.0, 37.0), ORANGE);
        text(p, if done { "Time's up" } else { "Timer" }, &self.fmts.head, rect(x0 + 23.0, 27.0, x1 - 20.0, 50.0), ORANGE, 1.0);
        let left = t.left(now_ms());
        let s = digits(left);
        let (f, y) = if s.len() > 5 { (&self.fmts.clock_s, 70.0) } else { (&self.fmts.clock, 63.0) };
        text(p, &s, f, rect(x0 - 1.0, y, x1 - 38.0, y + 44.0), HI, 1.0);
        let hot = self.hover == Some(Hit::TimerToggle);
        let e = D2D1_ELLIPSE { point: v(TIMER_BTN.0, TIMER_BTN.1), radiusX: 19.0, radiusY: 19.0 };
        p.rt.FillEllipse(&raw const e, p.ink(ORANGE, if hot { 0.3 } else { 0.18 }));
        p.play(TIMER_BTN, 0.85, matches!(t.clock, Clock::Running(_)), ORANGE, 1.0);
        if t.clock == Clock::Idle {
            for (i, m) in PRESETS.into_iter().enumerate() {
                let r = preset_rect(i);
                let on = t.secs == m * 60;
                let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 };
                let a = if on { 0.22 } else if self.hover == Some(Hit::Preset(m)) { 0.16 } else { 0.08 };
                p.rt.FillRoundedRectangle(&raw const rr, p.ink(if on { ORANGE } else { HI }, a));
                text(p, &m.to_string(), &self.fmts.small_c, rect(r.left, r.top + 2.5, r.right, r.bottom), if on { ORANGE } else { LO }, 1.0);
            }
            return;
        }
        let (c, a) = self.face(Hit::TimerReset, true);
        p.cross((x1 - 8.0, 38.0), 3.8, c, a * 0.7);
        let k = left as f32 / (t.secs.max(1) as f32 * 1000.0);
        for (to, c) in [(1.0, TRACK), (k.clamp(0.0, 1.0), ORANGE)] {
            if to > 0.0 {
                let r = D2D1_ROUNDED_RECT { rect: rect(x0, 137.0, x0 + ((x1 - x0) * to).max(5.0), 142.0), radiusX: 2.5, radiusY: 2.5 };
                p.rt.FillRoundedRectangle(&raw const r, p.ink(c, 1.0));
            }
        }
    }

    /// El temporizador a toda la página.
    unsafe fn paint_big(&self, p: &Pen) {
        let t = &self.store.timer;
        let disc = |(cx, r): (f32, f32), hot: bool| {
            let e = D2D1_ELLIPSE { point: v(cx, BIG_Y), radiusX: r, radiusY: r };
            p.rt.FillEllipse(&raw const e, p.ink(HI, if hot { 0.2 } else { 0.11 }));
        };
        disc(BIG_BACK, self.hover == Some(Hit::Back));
        p.chevron((BIG_BACK.0 - 1.0, BIG_Y), 6.0, -1.0, 0x00b4_b4bf);
        disc(BIG_PLAY, self.hover == Some(Hit::TimerToggle));
        p.play((BIG_PLAY.0, BIG_Y), 1.3, matches!(t.clock, Clock::Running(_)), ORANGE, 1.0);
        disc(BIG_STOP, self.hover == Some(Hit::TimerReset));
        p.cross((BIG_STOP.0, BIG_Y), 7.0, 0x00b4_b4bf, 1.0);
        if !matches!(t.clock, Clock::Idle | Clock::Done) {
            let rr = D2D1_ROUNDED_RECT { rect: BIG_FOCUS, radiusX: 29.0, radiusY: 29.0 };
            p.rt.FillRoundedRectangle(&raw const rr, p.ink(ORANGE, if self.hover == Some(Hit::Focus) { 0.28 } else { 0.17 }));
            p.corners((BIG_FOCUS.left + 30.0, BIG_Y), 7.0, ORANGE);
            text(p, "Focus", &self.fmts.title, rect(BIG_FOCUS.left + 49.0, BIG_Y - 11.5, BIG_FOCUS.right, BIG_Y + 14.0), ORANGE, 1.0);
        }
        let label = if t.clock == Clock::Done {
            "Time's up"
        } else if self.store.label.is_empty() {
            "Timer"
        } else {
            &self.store.label
        };
        text(p, label, &self.fmts.head_r, rect(360.0, 28.0, 652.0, 52.0), ORANGE, 0.8);
        text(p, &digits(t.left(now_ms())), &self.fmts.huge, rect(350.0, 46.0, 654.0, 140.0), ORANGE, 1.0);
    }

    /// Focus: solo la cuenta atrás, centrada en `cx`.
    pub unsafe fn paint_left(&self, p: &Pen, cx: f32, h: f32, a: f32) {
        let t = &self.store.timer;
        let c = if matches!(t.clock, Clock::Paused(_)) { LO } else { ORANGE };
        text(p, &digits(t.left(now_ms())), &self.fmts.head_c, rect(cx - 60.0, h / 2.0 - 10.0, cx + 60.0, h / 2.0 + 12.0), c, a);
    }

    unsafe fn paint_todos(&self, p: &Pen, dw: &IDWriteFactory, caret: bool) {
        let (x0, x1) = TODO_X;
        text(p, "To-dos", &self.fmts.head, rect(x0, 27.0, x1, 50.0), BLUE, 1.0);
        let left = self.store.todos.iter().filter(|t| !t.done).count();
        if self.store.todos.len() > TODO_ROWS {
            text(p, &format!("{left} left"), &self.fmts.small, rect(x1 - 42.0, 29.0, x1, 48.0), LO, 1.0);
        }
        for (k, t) in self.store.todos.iter().skip(self.todo_top).take(TODO_ROWS).enumerate() {
            let i = self.todo_top + k;
            let cy = TODO_Y + (k as f32 + 0.5) * TODO_H;
            let e = D2D1_ELLIPSE { point: v(x0 + 8.5, cy), radiusX: 8.0, radiusY: 8.0 };
            if t.done {
                p.rt.FillEllipse(&raw const e, p.ink(BLUE, 1.0));
                p.line(v(x0 + 5.0, cy + 0.3), v(x0 + 7.6, cy + 2.9), 1.7, 0x0010_1218);
                p.line(v(x0 + 7.6, cy + 2.9), v(x0 + 12.2, cy - 2.6), 1.7, 0x0010_1218);
            } else {
                let hot = self.hover == Some(Hit::Check(i));
                p.rt.DrawEllipse(&raw const e, p.ink(if hot { BLUE } else { LO }, 0.9), 1.4, None);
            }
            let on_row = matches!(self.hover, Some(Hit::Check(h) | Hit::Remove(h)) if h == i);
            let end = if on_row { x1 - 18.0 } else { x1 };
            let wide: Vec<u16> = t.text.encode_utf16().collect();
            if let Ok(l) = dw.CreateTextLayout(&wide, &self.fmts.body, end - x0 - 25.0, 22.0) {
                let _ = l.SetStrikethrough(t.done, DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 });
                p.rt.DrawTextLayout(v(x0 + 25.0, cy - 9.5), &l, p.ink(if t.done { LO } else { HI }, 1.0), D2D1_DRAW_TEXT_OPTIONS_CLIP);
            }
            if on_row {
                let (c, a) = self.face(Hit::Remove(i), true);
                p.cross((x1 - 7.0, cy), 3.4, c, a * 0.8);
            }
        }
        // Lo que se escribe es la tarea nueva.
        let y = if self.store.todos.is_empty() { TODO_Y } else { TODO_Y + TODO_H * TODO_ROWS as f32 } + TODO_H / 2.0;
        if self.draft.is_empty() {
            p.line(v(x0 + 4.0, y), v(x0 + 13.0, y), 1.5, LO);
            p.line(v(x0 + 8.5, y - 4.5), v(x0 + 8.5, y + 4.5), 1.5, LO);
            text(p, "Type to add a to-do", &self.fmts.body, rect(x0 + 25.0, y - 9.5, x1, y + 12.0), LO, 1.0);
        } else {
            self.paint_draft(p, dw, TODO_X, y, caret);
        }
    }

    /// Lo que se está escribiendo; si no cabe, se ve el final.
    unsafe fn paint_draft(&self, p: &Pen, dw: &IDWriteFactory, (x0, x1): (f32, f32), y: f32, caret: bool) {
        let wide: Vec<u16> = self.draft.encode_utf16().collect();
        let Ok(l) = dw.CreateTextLayout(&wide, &self.fmts.body, 4000.0, 22.0) else { return };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = l.GetMetrics(&raw mut m);
        let (w, room) = (m.widthIncludingTrailingWhitespace, x1 - x0 - 4.0);
        let x = x0 - (w - room).max(0.0);
        p.rt.PushAxisAlignedClip(&rect(x0 - 1.0, y - 14.0, x1, y + 14.0), D2D1_ANTIALIAS_MODE_ALIASED);
        p.rt.DrawTextLayout(v(x, y - 9.5), &l, p.ink(HI, 1.0), D2D1_DRAW_TEXT_OPTIONS_NONE);
        if caret {
            p.rt.FillRectangle(&rect(x + w + 1.0, y - 8.0, x + w + 2.5, y + 8.0), p.ink(BLUE, 1.0));
        }
        p.rt.PopAxisAlignedClip();
    }

    /// `k`: cuánto se ve, mientras el reproductor le hace sitio.
    unsafe fn paint_words(&self, p: &Pen, k: f32) {
        let (x0, x1) = LYRICS_X;
        let Words::Got(l) = &self.words else {
            if matches!(self.words, Words::Loading) {
                text(p, "Looking for lyrics…", &self.fmts.small_c, rect(x0, 87.0, x1, 110.0), LO, k);
            }
            return;
        };
        let on = self.sung().round();
        p.rt.PushAxisAlignedClip(&rect(x0, 12.0, x1, PAGE_H - 12.0), D2D1_ANTIALIAS_MODE_ALIASED);
        let first = (self.line - 3.0).max(0.0) as usize;
        for (i, (_, s)) in l.lines.iter().enumerate().skip(first).take(8) {
            let d = i as f32 - self.line;
            let y = PAGE_H / 2.0 + d * LINE_H;
            // Se apagan hacia arriba y hacia abajo.
            let a = (1.0 - d.abs() / 2.9).clamp(0.0, 1.0);
            let lit = !l.synced || (i as f32 - on).abs() < 0.5;
            text(p, s, &self.fmts.line, rect(x0, y - 12.0, x1, y + 14.0), if lit { HI } else { LO }, k * if lit { a.max(0.2) } else { a * 0.75 });
        }
        p.rt.PopAxisAlignedClip();
        if l.online && self.over_words {
            let (c, a) = self.face(Hit::LyricsOff, true);
            p.cross((x1 - 8.0, 22.0), 3.8, c, a * 0.7);
        }
    }
}

/// La barra de pestañas, centrada en `cx` y con su borde de arriba en `y`.
/// `k`: cuánto lleva del paso de la pestaña `from` a `on`.
pub unsafe fn paint_tabs(p: &Pen, nook: &Nook, (cx, y): (f32, f32), (from, on, k): (Page, Page, f32), hot: Option<Page>, bg: u32) {
    let seen = shown();
    let (spans, lit) = sliding(cx, from, on, k, seen);
    let r = rect(spans[0].0 - TAB_PAD, y, spans[TABS - 1].1 + TAB_PAD, y + TABS_H);
    p.body(r, TABS_H / 2.0, bg);
    let cy = y + TABS_H / 2.0;
    let h = TABS_H / 2.0 - TAB_PAD;
    let rr = D2D1_ROUNDED_RECT { rect: rect(lit.0, cy - h, lit.1, cy + h), radiusX: h, radiusY: h };
    p.rt.FillRoundedRectangle(&raw const rr, p.ink(0x003c_3c41, 1.0));
    for (page, (x0, x1)) in Page::ALL.into_iter().zip(spans).filter(|(p, _)| seen[p.index()]) {
        let active = page == on;
        let c = if active || hot == Some(page) { HI } else { 0x00b4_b4bf };
        // Icono y nombre van centrados juntos; el icono se desliza hasta ahí.
        let named = if active { k } else if page == from { 1.0 - k } else { 0.0 };
        let ix = x0 + mix(TAB_W / 2.0, icon_x(nook.names[page.index()]), named);
        match page {
            Page::Search => {
                let e = D2D1_ELLIPSE { point: v(ix - 1.5, cy - 1.5), radiusX: 5.4, radiusY: 5.4 };
                p.rt.DrawEllipse(&raw const e, p.ink(c, 1.0), 1.7, None);
                p.line(v(ix + 2.5, cy + 2.5), v(ix + 6.6, cy + 6.6), 1.9, c);
            }
            Page::Nook => {
                let pts = [(-6.8, -0.4), (0.0, -7.0), (6.8, -0.4), (6.8, 6.8), (2.2, 6.8), (2.2, 1.8), (-2.2, 1.8), (-2.2, 6.8), (-6.8, 6.8), (-6.8, -0.4)];
                for w in pts.windows(2) {
                    p.line(v(ix + w[0].0, cy + w[0].1), v(ix + w[1].0, cy + w[1].1), 1.6, c);
                }
            }
            Page::Music => p.note((ix, cy), 0.9, c),
            Page::Calendar => {
                let rr = D2D1_ROUNDED_RECT { rect: rect(ix - 6.8, cy - 5.6, ix + 6.8, cy + 7.0), radiusX: 2.6, radiusY: 2.6 };
                p.rt.DrawRoundedRectangle(&raw const rr, p.ink(c, 1.0), 1.6, None);
                p.line(v(ix - 6.0, cy - 1.6), v(ix + 6.0, cy - 1.6), 1.6, c);
                for dx in [-3.2, 3.2] {
                    p.line(v(ix + dx, cy - 7.8), v(ix + dx, cy - 5.0), 1.6, c);
                }
            }
        }
        if active {
            text(p, page.label(), &nook.fmts.small, rect(ix + ICON_R + ICON_GAP, cy - 8.5, x1, cy + 10.0), HI, k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_counts_pauses_and_goes_on() {
        let mut t = Timer { secs: 60, clock: Clock::Idle };
        t.toggle(1_000);
        assert_eq!((t.clock, t.left(11_000)), (Clock::Running(61_000), 50_000));
        t.toggle(11_000);
        assert_eq!(t.left(999_000), 50_000);
        t.nudge(true); // En pausa no se toca.
        assert_eq!(t.secs, 60);
        t.toggle(100_000);
        assert_eq!((t.left(150_000), t.left(900_000)), (0, 0));
        t.clock = Clock::Done;
        t.nudge(false);
        assert_eq!((t.secs, t.clock), (60, Clock::Idle));
        t.nudge(true);
        assert_eq!(t.secs, 120);
    }

    #[test]
    fn digits_reach_zero_only_at_the_end() {
        assert_eq!([digits(0), digits(1), digits(65_000), digits(3_725_000)], ["0:00", "0:01", "1:05", "1:02:05"]);
    }

    #[test]
    fn store_survives_a_restart_and_forgets_an_old_timer() {
        let s = Store {
            timer: Timer { secs: 300, clock: Clock::Running(5_000) },
            label: "Coffee".into(),
            todos: vec![Todo { text: "Call Ana".into(), done: true }],
            events: Vec::new(),
            lyrics: true,
        };
        assert_eq!(Store::from_json(&s.to_json(), 1_000), s);
        assert_eq!(Store::from_json(&s.to_json(), 9_000).timer.clock, Clock::Idle);
        let paused = Store { timer: Timer { secs: 300, clock: Clock::Paused(7) }, ..s };
        assert_eq!(Store::from_json(&paused.to_json(), 9_000), paused);
        let empty = Store::from_json(&Value::Null, 0);
        assert!(empty.todos.is_empty() && !empty.lyrics && empty.timer.secs == 1500);
        assert_eq!(Store::from_json(&json!({"timer": {"secs": 0}, "todos": 3}), 0), empty);
    }

    #[test]
    fn icon_and_name_are_centered_together() {
        for name in [28.0, 36.0, 52.0] {
            let left = icon_x(name) - ICON_R;
            let right = TAB_ON_W - (icon_x(name) + ICON_R + ICON_GAP + name);
            assert!((left - right).abs() < 0.01 && left > 10.0, "{name}");
        }
    }

    #[test]
    fn without_lyrics_the_player_fills_the_page() {
        let (full, half) = (Deck::new(Page::Music, 0.0), Deck::new(Page::Music, 1.0));
        assert!((full.x.0 + full.x.1 - 680.0).abs() < 0.01 && (full.knob(2) - 340.0).abs() < 0.01);
        assert!(half.x.1 < LYRICS_X.0 && half.knob(4) < half.x.1);
        // Los mandos no pisan el botón de la letra.
        assert!(full.knob(4) + 20.0 < LYRICS_BTN.left);
    }

    #[test]
    fn tabs_are_centered_and_hit_where_they_are_drawn() {
        for on in Page::ALL {
            let s = tab_spans(340.0, on, [true; TABS]);
            assert!((s[0].0 + s[TABS - 1].1 - 680.0).abs() < 0.01);
            for (p, (a, b)) in Page::ALL.into_iter().zip(s) {
                assert_eq!(tab_at(340.0, on, f32::midpoint(a, b), 10.0), Some(p));
            }
            assert_eq!(tab_at(340.0, on, s[0].0 - 1.0, 10.0), None);
            assert_eq!(tab_at(340.0, on, 340.0, TABS_H + 1.0), None);
            assert_eq!(on.step(false).step(true), on);
            assert_eq!(sliding(340.0, on.step(false), on, 1.0, [true; TABS]), (s, s[on.index()]));
        }
    }

    #[test]
    fn a_third_of_a_cover_is_its_average() {
        // 7 px: la fila y la columna que sobran se quedan fuera.
        let b: Vec<u8> = (0..7 * 7).flat_map(|i| [if i % 7 < 3 { 90 } else { 9 }, (i % 3) as u8, 0, 255]).collect();
        let (out, px) = third(&b, 7);
        assert_eq!((px, out.len()), (2, 16));
        assert_eq!((out[0], out[3], out[4], out[7]), (90, 255, 9, 255));
        assert_eq!(third(&[], 7), (Vec::new(), 0));
    }

    #[test]
    fn hidden_tabs_take_no_room() {
        let s = tab_spans(340.0, Page::Nook, [true, true, false, false]);
        assert!((s[0].0 + s[TABS - 1].1 - 680.0).abs() < 0.01);
        assert!((s[TABS - 1].1 - s[0].0 - TAB_W - TAB_ON_W).abs() < 0.01);
        assert!(s[2..].iter().all(|(a, b)| (a - b).abs() < 0.01));
    }
}
