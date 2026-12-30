//! La papelera en el escritorio: cuánto ocupa, cuántos archivos tiene y un
//! botón para vaciarla.
//!
//! Hecha para no notarse: no hay temporizador que la mire. Windows avisa cuando
//! cambia (`SHChangeNotifyRegister`), se lee en un hilo que dura lo que la
//! lectura, y solo se repinta si cambia algo de lo que se ve. Apagada en los
//! ajustes, ni ventana llega a tener.
//!
//! Va pegada al escritorio, detrás de todas las ventanas: su dueña es la del
//! escritorio, así que sigue ahí con Win+D.
//!
//! Las `unsafe fn` tienen la misma condición que las de `overlay`.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

use super::{mouse_xy, rgba, rrect, text_width, with_state, Action, Gfx, Surface, Theme, ON_CLICK, WM_MOUSELEAVE};

/// Algo cambió en la papelera (lo manda Windows).
const WM_CHANGED: u32 = WM_APP + 1;
/// Lectura terminada: `wparam`, bytes; `lparam`, archivos (-1: no se pudo).
const WM_READ: u32 = WM_APP + 2;
/// Lo mismo, tras vaciarla.
const WM_EMPTIED: u32 = WM_APP + 3;

const T_READ: usize = 1;
const T_SURE: usize = 2;
/// Borrar mil archivos son mil avisos: se lee una vez por cada `SETTLE` ms.
const SETTLE: u32 = 600;
/// Lo que espera el segundo clic antes de volver a "Empty" (ms).
const SURE: u32 = 3000;

// Medidas a escala 100 %.
const W: f32 = 168.0;
const H: f32 = 126.0;
const PAD: f32 = 14.0;
const EDGE: f32 = 24.0;
/// El botón: (izquierda, arriba, derecha, abajo).
const BUTTON: (f32, f32, f32, f32) = (PAD, 87.0, PAD + 78.0, 114.0);
/// Menos de esto es un clic; más, arrastrarla.
const DRAG: f32 = 4.0;

/// Lo que hay dentro, sumando todos los discos.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Content {
    bytes: u64,
    items: u64,
}

fn content() -> Option<Content> {
    let mut q = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    // SAFETY: `q` es local y `cbSize` dice su tamaño real; sin ruta, todas.
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &raw mut q) }.ok()?;
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    Some(Content { bytes: n(q.i64Size), items: n(q.i64NumItems) })
}

/// Lee la papelera (vaciándola antes, si `empty`) en otro hilo: con muchos
/// archivos o un disco dormido, tarda. `false` si no se pudo ni empezar.
fn work(hwnd: HWND, empty: bool) -> bool {
    let h = hwnd.0 as isize;
    let run = move || {
        // SAFETY: COM se inicia y se cierra en este hilo; sin ruta, todos los
        // discos; `PostMessageW` admite cualquier handle.
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            if empty {
                // Ya se confirmó en el botón.
                let _ = SHEmptyRecycleBinW(None, PCWSTR::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI);
            }
            let (bytes, items) = content().map_or((0, -1), |c| (c.bytes as usize, c.items as isize));
            if com {
                CoUninitialize();
            }
            let m = if empty { WM_EMPTIED } else { WM_READ };
            let _ = PostMessageW(Some(HWND(h as _)), m, WPARAM(bytes), LPARAM(items));
        }
    };
    std::thread::Builder::new().name("rg-bin".into()).spawn(run).is_ok()
}

/// Número y unidad, como los enseña el Explorador: "1.2" "GB".
pub fn size_text(bytes: u64) -> (String, &'static str) {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (bytes as f64, 0);
    // Desde 999,5 se redondearía a cuatro cifras: a la unidad siguiente.
    while v >= 999.5 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    let text = if i == 0 || v >= 99.95 { format!("{v:.0}") } else { format!("{v:.1}") };
    (text, UNITS[i])
}

fn items_text(n: u64) -> String {
    match n {
        0 => "Nothing to empty".into(),
        1 => "1 item".into(),
        n => format!("{n} items"),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Idle,
    /// Un clic en "Empty": el siguiente la vacía.
    Sure,
    Emptying,
}

fn button_text(stage: Stage) -> &'static str {
    match stage {
        Stage::Idle => "Empty",
        Stage::Sure => "Sure?",
        Stage::Emptying => "Emptying\u{2026}",
    }
}

/// ¿Cae (x, y), a escala 100 %, en el botón?
fn on_button(x: f32, y: f32) -> bool {
    let (l, t, r, b) = BUTTON;
    (l..r).contains(&x) && (t..b).contains(&y)
}

/// Mete una tarjeta de `size` en la zona de trabajo `a`.
fn inside((x, y): (i32, i32), size: (i32, i32), a: RECT) -> (i32, i32) {
    (x.min(a.right - size.0).max(a.left), y.min(a.bottom - size.1).max(a.top))
}

/// Blanco o negro, lo que se lea sobre `c`.
fn ink(c: D2D1_COLOR_F) -> u32 {
    if 0.299 * c.r + 0.587 * c.g + 0.114 * c.b > 0.55 { 0 } else { 0x00ff_ffff }
}

/// Todo lo que decide qué se ve: si no cambia, no se repinta.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Look {
    content: Content,
    stage: Stage,
    hover: bool,
    light: bool,
    accent: [u32; 3],
    size: (i32, i32),
}

/// El ratón pulsado sobre la tarjeta.
struct Grab {
    /// Dónde se pulsó, dentro de la ventana.
    at: (f32, f32),
    moved: bool,
}

/// Lo que pide un clic, ya fuera de `with_state`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Click {
    /// Abrir la papelera en el Explorador.
    Open,
    /// Guardar dónde se ha dejado.
    Moved(i32, i32),
}

#[allow(clippy::struct_excessive_bools)]
pub(super) struct Bin {
    surf: Surface,
    on: bool,
    scale: f32,
    /// Dónde está, en píxeles de pantalla.
    pos: (i32, i32),
    /// `None` hasta la primera lectura: antes no se enseña.
    content: Option<Content>,
    stage: Stage,
    hover: bool,
    grab: Option<Grab>,
    reading: bool,
    /// Cambió mientras se leía.
    again: bool,
    /// Registro de avisos de Windows (0: ninguno).
    notify: u32,
    /// Lo último pintado; `None` si la ventana está escondida.
    look: Option<Look>,
}

impl Bin {
    /// Crea la ventana, escondida y sin avisos.
    pub(super) unsafe fn new(hinst: HINSTANCE, gfx: &Gfx) -> Option<Self> {
        let class = w!("MusicRGBin");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            ..Default::default()
        });
        let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let title = w!("RG Tools - Recycle Bin");
        let hwnd = CreateWindowExW(ex, class, title, WS_POPUP, 0, 0, 1, 1, None, None, Some(hinst), None).ok()?;
        Self::with(hwnd, gfx)
    }

    unsafe fn with(hwnd: HWND, gfx: &Gfx) -> Option<Self> {
        Some(Self {
            surf: Surface::new(hwnd, gfx)?,
            on: false,
            scale: 1.0,
            pos: (0, 0),
            content: None,
            stage: Stage::Idle,
            hover: false,
            grab: None,
            reading: false,
            again: false,
            notify: 0,
            look: None,
        })
    }

    pub(super) unsafe fn set(&mut self, on: bool) {
        if on == self.on {
            return;
        }
        self.on = on;
        if on {
            self.listen();
            self.read();
        } else {
            self.deafen();
            self.calm();
            let _ = KillTimer(Some(self.surf.hwnd), T_READ);
            self.content = None;
            if self.look.take().is_some() {
                let _ = ShowWindow(self.surf.hwnd, SW_HIDE);
            }
        }
    }

    /// Pide a Windows que avise cuando cambie la papelera.
    unsafe fn listen(&mut self) {
        self.deafen();
        let Ok(id) = SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, None) else { return };
        let entry = SHChangeNotifyEntry { pidl: id, fRecursive: true.into() };
        let from = SHCNRF_ShellLevel | SHCNRF_InterruptLevel | SHCNRF_NewDelivery;
        self.notify =
            SHChangeNotifyRegister(self.surf.hwnd, from, SHCNE_ALLEVENTS.0 as i32, WM_CHANGED, 1, &raw const entry);
        CoTaskMemFree(Some(id.cast()));
    }

    unsafe fn deafen(&mut self) {
        if self.notify != 0 {
            let _ = SHChangeNotifyDeregister(std::mem::take(&mut self.notify));
        }
    }

    unsafe fn read(&mut self) {
        if self.reading {
            self.again = true;
        } else {
            self.reading = work(self.surf.hwnd, false);
        }
    }

    /// Deja de preguntar "Sure?".
    unsafe fn calm(&mut self) {
        let _ = KillTimer(Some(self.surf.hwnd), T_SURE);
        if self.stage == Stage::Sure {
            self.stage = Stage::Idle;
        }
    }

    /// Repinta si algo se ve distinto (acento, tema, pantallas).
    pub(super) unsafe fn refresh(&mut self, gfx: &Gfx, theme: &Theme) {
        if self.look.is_some() && self.grab.is_none() {
            self.show(gfx, theme);
        }
    }

    /// La coloca, la pinta si hace falta y la enseña.
    unsafe fn show(&mut self, gfx: &Gfx, theme: &Theme) {
        if !self.on || self.content.is_none() {
            return;
        }
        let was = self.pos;
        self.place();
        let look = self.now(theme);
        let hidden = self.look.is_none();
        if self.look != Some(look) {
            self.draw(gfx, theme);
            self.look = Some(look);
        } else if was == self.pos {
            return;
        }
        self.surf.present(self.pos.0, self.pos.1, 1.0);
        if hidden {
            let _ = ShowWindow(self.surf.hwnd, SW_SHOWNOACTIVATE);
            self.sink();
        }
    }

    /// Dónde va: donde se dejó o arriba a la derecha, siempre entera dentro de
    /// una pantalla. Si esa pantalla no está, no olvida el sitio guardado.
    unsafe fn place(&mut self) {
        let saved = crate::settings::bin_pos();
        let mon = match saved {
            Some((x, y)) => MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
        };
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &raw mut mi).as_bool() {
            return;
        }
        let (mut dpi, mut dpi_y) = (96, 96);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &raw mut dpi, &raw mut dpi_y);
        let s = dpi.max(96) as f32 / 96.0;
        self.scale = s;
        let size = ((W * s).round() as i32, (H * s).round() as i32);
        self.surf.resize(size.0, size.1);
        let area = mi.rcWork;
        let edge = (EDGE * s) as i32;
        self.pos = inside(saved.unwrap_or((area.right - size.0 - edge, area.top + edge)), size, area);
    }

    /// Justo encima del escritorio y debajo de todo lo demás.
    unsafe fn sink(&self) {
        let h = self.surf.hwnd;
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        let Ok(desktop) = FindWindowW(w!("Progman"), None) else {
            let _ = SetWindowPos(h, Some(HWND_BOTTOM), 0, 0, 0, 0, flags);
            return;
        };
        SetWindowLongPtrW(h, GWLP_HWNDPARENT, desktop.0 as isize);
        if let Ok(over) = GetWindow(desktop, GW_HWNDPREV) {
            if over != h {
                let _ = SetWindowPos(h, Some(over), 0, 0, 0, 0, flags);
            }
        }
    }

    fn now(&self, theme: &Theme) -> Look {
        let a = theme.accent;
        Look {
            content: self.content.unwrap_or_default(),
            stage: self.stage,
            hover: self.hover,
            light: theme.light,
            accent: [a.r, a.g, a.b].map(f32::to_bits),
            size: (self.surf.w, self.surf.h),
        }
    }

    unsafe fn draw(&self, gfx: &Gfx, theme: &Theme) {
        let (s, rt) = (self.scale, &self.surf.rt);
        let c = self.content.unwrap_or_default();
        let fg = |a| rgba(theme.fg(), a);
        rt.BeginDraw();
        rt.Clear(Some(&rgba(0, 0.0)));
        // Opaca lo justo para leerse sobre cualquier fondo.
        let card = rrect(0.5, 0.5, self.surf.w as f32 - 0.5, self.surf.h as f32 - 0.5, 9.0 * s);
        self.surf.fill(&card, if theme.light { rgba(0x00f6_f6f8, 0.84) } else { rgba(0x0014_1418, 0.76) });
        let line = fg(0.12);
        self.surf.brush.SetColor(&raw const line);
        rt.DrawRoundedRectangle(&raw const card, &self.surf.brush, 1.0, None);

        self.trash(PAD + 6.0, 21.5, fg(0.8));
        self.label(gfx, "Recycle Bin", 12.0, false, (PAD + 20.0, 13.0), fg(0.85));
        let (n, unit) = size_text(c.bytes);
        let end = self.label(gfx, &n, 26.0, true, (PAD - 1.0, 30.0), fg(0.96));
        self.label(gfx, unit, 12.0, false, (end + 5.0, 46.5), fg(0.7));
        self.label(gfx, &items_text(c.items), 11.5, false, (PAD, 65.0), fg(0.65));

        // El botón, apagado si no hay nada que vaciar.
        let (l, t, r, b) = BUTTON;
        let live = c.items > 0 && self.stage != Stage::Emptying;
        let face = match self.stage {
            _ if !live => fg(0.1),
            Stage::Sure => rgba(super::stats::WARN, 1.0),
            _ => theme.accent,
        };
        let shape = rrect(l * s, t * s, r * s, b * s, 5.0 * s);
        self.surf.fill(&shape, D2D1_COLOR_F { a: if live && self.hover { 0.86 } else { face.a }, ..face });
        let text = if live { rgba(ink(face), 0.95) } else { fg(0.45) };
        if let Some(tl) = self.text(gfx, button_text(self.stage), 12.0, true) {
            self.surf.text(&tl, ((l + r) * s - text_width(&tl)) / 2.0, (t + 5.0) * s, text);
        }
        let _ = rt.EndDraw(None, None);
    }

    unsafe fn text(&self, gfx: &Gfx, text: &str, size: f32, bold: bool) -> Option<IDWriteTextLayout> {
        let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        gfx.layout(text, &gfx.ui, size * self.scale, weight, (W - PAD) * self.scale)
    }

    /// Texto en (x, y) a escala 100 %; devuelve dónde acaba, también a 100 %.
    unsafe fn label(&self, gfx: &Gfx, t: &str, size: f32, bold: bool, (x, y): (f32, f32), c: D2D1_COLOR_F) -> f32 {
        let Some(t) = self.text(gfx, t, size, bold) else { return x };
        self.surf.text(&t, x * self.scale, y * self.scale, c);
        x + text_width(&t) / self.scale
    }

    /// Un cubo de basura centrado en (cx, cy), a escala 100 %.
    unsafe fn trash(&self, cx: f32, cy: f32, c: D2D1_COLOR_F) {
        let s = self.scale;
        self.surf.brush.SetColor(&raw const c);
        let line = |a: (f32, f32), b: (f32, f32)| {
            let v = |p: (f32, f32)| Vector2 { X: (cx + p.0) * s, Y: (cy + p.1) * s };
            // SAFETY: como el resto del dibujo, dentro de `BeginDraw`.
            unsafe { self.surf.rt.DrawLine(v(a), v(b), &self.surf.brush, 1.2 * s, None) };
        };
        // Tapa y asa, cuerpo, y dos rayas.
        line((-6.0, -4.0), (6.0, -4.0));
        line((-2.2, -4.0), (-2.2, -6.2));
        line((-2.2, -6.2), (2.2, -6.2));
        line((2.2, -6.2), (2.2, -4.0));
        line((-4.6, -4.0), (-3.9, 6.2));
        line((-3.9, 6.2), (3.9, 6.2));
        line((3.9, 6.2), (4.6, -4.0));
        line((-1.4, -1.2), (-1.4, 3.6));
        line((1.4, -1.2), (1.4, 3.6));
    }

    /// El botón del ratón se ha soltado en (x, y) de la ventana.
    unsafe fn release(&mut self, x: f32, y: f32) -> Option<Click> {
        let grab = self.grab.take()?;
        if grab.moved {
            return Some(Click::Moved(self.pos.0, self.pos.1));
        }
        let s = self.scale;
        // Pulsar en un sitio y soltar en otro no es un clic en el botón.
        match (on_button(grab.at.0 / s, grab.at.1 / s), on_button(x / s, y / s)) {
            (false, false) => return Some(Click::Open),
            (true, true) if self.content.is_some_and(|c| c.items > 0) => self.press(),
            _ => {}
        }
        None
    }

    unsafe fn press(&mut self) {
        match self.stage {
            Stage::Idle => {
                self.stage = Stage::Sure;
                SetTimer(Some(self.surf.hwnd), T_SURE, SURE, None);
            }
            Stage::Sure => {
                self.calm();
                if work(self.surf.hwnd, true) {
                    self.stage = Stage::Emptying;
                }
            }
            Stage::Emptying => {}
        }
    }

    unsafe fn drag(&mut self, x: f32, y: f32) {
        let Some(g) = &mut self.grab else { return };
        let (dx, dy) = (x - g.at.0, y - g.at.1);
        // El botón no arrastra.
        if on_button(g.at.0 / self.scale, g.at.1 / self.scale) {
            return;
        }
        if g.moved || dx.abs().max(dy.abs()) > DRAG * self.scale {
            g.moved = true;
            self.pos = (self.pos.0 + dx as i32, self.pos.1 + dy as i32);
            let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(self.surf.hwnd, None, self.pos.0, self.pos.1, 0, 0, flags);
        }
    }

    unsafe fn on_msg(&mut self, gfx: &Gfx, theme: &Theme, m: u32, wp: WPARAM, lp: LPARAM) {
        let h = self.surf.hwnd;
        match m {
            WM_CHANGED if self.on => {
                // Sin reiniciarlo: con avisos seguidos, también se lee.
                if !self.again {
                    self.again = true;
                    SetTimer(Some(h), T_READ, SETTLE, None);
                }
                return;
            }
            WM_TIMER if wp.0 == T_READ => {
                let _ = KillTimer(Some(h), T_READ);
                self.again = false;
                self.read();
                return;
            }
            WM_TIMER if wp.0 == T_SURE => self.calm(),
            WM_READ | WM_EMPTIED => {
                if m == WM_EMPTIED {
                    self.stage = Stage::Idle;
                } else {
                    self.reading = false;
                }
                if let Ok(items) = u64::try_from(lp.0) {
                    self.content = Some(Content { bytes: wp.0 as u64, items });
                }
                if m == WM_READ && std::mem::take(&mut self.again) {
                    self.read();
                }
                if self.content.is_some_and(|c| c.items == 0) {
                    self.calm();
                }
            }
            WM_LBUTTONDOWN => {
                self.grab = Some(Grab { at: mouse_xy(lp), moved: false });
                SetCapture(h);
            }
            WM_CAPTURECHANGED => self.grab = None,
            WM_MOUSEMOVE => {
                let (x, y) = mouse_xy(lp);
                if self.grab.is_some() {
                    self.drag(x, y);
                    return;
                }
                let over = on_button(x / self.scale, y / self.scale);
                if over == self.hover {
                    return;
                }
                self.hover = over;
                if over {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: h,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&raw mut t);
                }
            }
            WM_MOUSELEAVE => self.hover = false,
            _ => return,
        }
        if self.grab.is_none() {
            self.show(gfx, theme);
        }
    }

    /// El Explorador se ha reiniciado: hay otro escritorio, y los avisos los
    /// daba el anterior.
    unsafe fn explorer_restarted(&mut self) {
        if self.on {
            self.listen();
            self.sink();
            self.read();
        }
    }
}

/// El mensaje con el que el Explorador dice que ha arrancado.
pub(super) fn taskbar_created() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    // SAFETY: el nombre es una constante terminada en nulo.
    *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let bin = |f: &mut dyn FnMut(&mut Bin, &Gfx, &Theme)| {
        with_state(|s| {
            if let Some(b) = &mut s.bin {
                f(b, &s.gfx, &s.theme);
            }
        });
    };
    match m {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP => {
            let (x, y) = mouse_xy(lp);
            let mut click = None;
            // SAFETY: estamos en el hilo `rg-overlay`.
            bin(&mut |b, _, _| click = unsafe { b.release(x, y) });
            match click {
                Some(Click::Open) => super::stats::open("shell:RecycleBinFolder".into()),
                Some(Click::Moved(x, y)) => ON_CLICK.with(|c| {
                    if let Some(f) = c.borrow().as_ref() {
                        f(Action::BinMoved(x, y));
                    }
                }),
                None => {}
            }
            // Después de guardar el sitio: al soltar el ratón se recoloca.
            let _ = ReleaseCapture();
            // SAFETY: igual que arriba.
            bin(&mut |b, g, t| unsafe { b.show(g, t) });
            return LRESULT(0);
        }
        WM_CHANGED => {
            // El aviso trae memoria compartida, que hay que soltar.
            let lock = SHChangeNotification_Lock(HANDLE(wp.0 as _), lp.0 as u32, None, None);
            if !lock.is_invalid() {
                let _ = SHChangeNotification_Unlock(lock);
            }
            // SAFETY: igual que arriba.
            bin(&mut |b, g, t| unsafe { b.on_msg(g, t, m, wp, lp) });
            return LRESULT(0);
        }
        WM_TIMER | WM_READ | WM_EMPTIED | WM_LBUTTONDOWN | WM_CAPTURECHANGED | WM_MOUSEMOVE | WM_MOUSELEAVE => {
            // SAFETY: igual que arriba.
            bin(&mut |b, g, t| unsafe { b.on_msg(g, t, m, wp, lp) });
        }
        _ if m == taskbar_created() => {
            // SAFETY: igual que arriba.
            bin(&mut |b, _, _| unsafe { b.explorer_restarted() });
        }
        _ => {}
    }
    DefWindowProcW(h, m, wp, lp)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_in_explorer() {
        let t = |b| {
            let (n, u) = size_text(b);
            format!("{n} {u}")
        };
        assert_eq!([t(0), t(999), t(1000)], ["0 B", "999 B", "1.0 KB"]);
        assert_eq!([t(1_288_490_189), t(150 << 20), t(1023 << 20)], ["1.2 GB", "150 MB", "1.0 GB"]);
        assert_eq!([items_text(0), items_text(1), items_text(37)], ["Nothing to empty", "1 item", "37 items"]);
    }

    #[test]
    fn it_always_stays_on_a_screen() {
        let a = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        assert_eq!(inside((500, 300), (168, 126), a), (500, 300));
        assert_eq!(inside((5000, -40), (168, 126), a), (1752, 0));
        // Pantalla a la izquierda de la principal: coordenadas negativas.
        let left = RECT { left: -1920, right: 0, ..a };
        assert_eq!(inside((-3000, 2000), (168, 126), left), (-1920, 914));
    }

    /// Vaciar pide dos clics en el botón, y un clic fuera solo la abre.
    #[test]
    fn one_click_never_empties() {
        // SAFETY: todo se crea, se usa y se suelta en este hilo; la ventana es
        // nula y no se llega al segundo clic.
        unsafe {
            let gfx = Gfx::new().unwrap();
            let mut b = Bin::with(HWND::default(), &gfx).unwrap();
            let click = |b: &mut Bin, from: (f32, f32), to: (f32, f32)| {
                b.grab = Some(Grab { at: from, moved: false });
                b.release(to.0, to.1)
            };
            let (button, body) = ((BUTTON.0 + 5.0, BUTTON.1 + 5.0), (PAD, PAD));
            // Vacía: el botón no hace nada.
            b.content = Some(Content::default());
            assert_eq!((click(&mut b, button, button), b.stage), (None, Stage::Idle));
            b.content = Some(Content { bytes: 5, items: 1 });
            assert_eq!((click(&mut b, body, body), b.stage), (Some(Click::Open), Stage::Idle));
            assert_eq!((click(&mut b, body, button), b.stage), (None, Stage::Idle));
            assert_eq!((click(&mut b, button, body), b.stage), (None, Stage::Idle));
            assert_eq!((click(&mut b, button, button), b.stage), (None, Stage::Sure));
            b.calm();
            assert_eq!(b.stage, Stage::Idle);
        }
    }

    #[test]
    fn texts_fit() {
        // SAFETY: todo se crea, se usa y se suelta en este hilo.
        unsafe {
            let gfx = Gfx::new().unwrap();
            let b = Bin::with(HWND::default(), &gfx).unwrap();
            for stage in [Stage::Idle, Stage::Sure, Stage::Emptying] {
                let w = text_width(&b.text(&gfx, button_text(stage), 12.0, true).unwrap());
                assert!(w <= BUTTON.2 - BUTTON.0 - 10.0, "{stage:?}: {w}");
            }
            assert_eq!([ink(rgba(0x00ff_ffff, 1.0)), ink(rgba(0x005b_3dff, 1.0))], [0, 0x00ff_ffff]);
        }
    }
}
