//! Medidores de CPU, RAM, espacio libre del disco de Windows y lo llenos que
//! están los demás discos: pastillas sobre la barra de tareas, junto al área de
//! notificación.
//!
//! Hechos para no notarse: una lectura cada `EVERY` ms con un temporizador que
//! Windows puede juntar con otros, sin hilos ni procesos propios, y solo se
//! repinta si cambia algo de lo que se ve. Con la pantalla apagada o la sesión
//! bloqueada no hay temporizador; con algo a pantalla completa solo se mira,
//! cada `BUSY` ms, si ya terminó.
//!
//! Las `unsafe fn` tienen la misma condición que las de `overlay`.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING};
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{w, HSTRING, PCWSTR};
use windows_numerics::Vector2;

use super::{fullscreen_busy, raise, reg_dword, rgba, rrect, taskbar, text_width, tray_left, with_state, ADVANCED};
use super::{Gfx, Surface, Theme};
use crate::search::fixed_drives;
use crate::settings::Meters;

const T_SAMPLE: usize = 1;
/// Entre lecturas, y cuánto puede retrasarlas Windows para agruparlas.
const EVERY: u32 = 2000;
const SLACK: u32 = 500;
/// Con algo a pantalla completa.
const BUSY: u32 = 5000;

/// Lecturas en la gráfica (con `EVERY`, los últimos 48 s).
const HISTORY: usize = 24;
/// Desde este % de RAM el anillo avisa en naranja.
const HIGH: u32 = 80;
const WARN: u32 = 0x00ff_8a3d;
/// Y desde este % de disco ocupado.
const FULL: u32 = 90;
/// El disco cambia despacio: se mira una de cada tantas lecturas (30 s).
const DISK_EVERY: u32 = 15;

// Medidas a escala 100 %.
const PILL_H: f32 = 34.0;
const CPU_W: f32 = 132.0;
const RAM_W: f32 = 134.0;
const DISK_W: f32 = 128.0;
/// La de los otros discos es redonda.
const OTHERS_W: f32 = PILL_H;
/// Anillos que caben en ella.
const RINGS: usize = 3;
const GAP: f32 = 6.0;
const MARGIN: f32 = 8.0;
const SPARK_W: f32 = 48.0;
const SPARK_H: f32 = 14.0;

/// Tiempos acumulados de todos los núcleos (en unidades de 100 ns).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Times {
    idle: u64,
    /// Núcleo + usuario; el del núcleo ya incluye el inactivo.
    total: u64,
}

impl Times {
    fn now() -> Option<Self> {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: los tres punteros son variables locales vivas.
        unsafe { GetSystemTimes(Some(&raw mut idle), Some(&raw mut kernel), Some(&raw mut user)) }.ok()?;
        let n = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        Some(Self { idle: n(idle), total: n(kernel) + n(user) })
    }

    /// Parte ocupada (0-1) desde `before`; `None` si no ha pasado tiempo.
    fn busy_since(self, before: Self) -> Option<f32> {
        let total = self.total.checked_sub(before.total).filter(|t| *t > 0)?;
        let idle = self.idle.saturating_sub(before.idle).min(total);
        Some((1.0 - idle as f64 / total as f64) as f32)
    }
}

/// RAM en uso: % y décimas de GB, como las enseña el Administrador de tareas.
fn memory() -> Option<(u32, u32)> {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `m` es local y `dwLength` dice su tamaño real.
    unsafe { GlobalMemoryStatusEx(&raw mut m) }.ok()?;
    Some((m.dwMemoryLoad.min(100), tenths_of_gb(m.ullTotalPhys.saturating_sub(m.ullAvailPhys))))
}

fn tenths_of_gb(bytes: u64) -> u32 {
    (bytes as f64 * 10.0 / f64::from(1u32 << 30)).round() as u32
}

/// La unidad de Windows, normalmente `C:`.
fn system_drive() -> String {
    std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())
}

/// Un disco (`C:`): % ocupado y GB libres, como los enseña el Explorador.
fn space(drive: &str) -> Option<(u32, u32)> {
    let (mut free, mut total) = (0u64, 0u64);
    let root = HSTRING::from(format!("{drive}\\"));
    // SAFETY: `root` vive toda la llamada y los otros punteros son locales.
    unsafe { GetDiskFreeSpaceExW(&root, Some(&raw mut free), Some(&raw mut total), None) }.ok()?;
    let used = 1.0 - free as f64 / total.max(1) as f64;
    Some((percent(used as f32), (free >> 30) as u32))
}

/// % ocupado de los discos fijos que no son el de Windows, por orden de letra.
fn other_disks() -> Vec<u32> {
    let system = system_drive();
    let all = fixed_drives().into_iter().filter(|d| !d.eq_ignore_ascii_case(&system));
    fullest(all.filter_map(|d| space(&d)).map(|s| s.0).collect())
}

/// Los `RINGS` más llenos, sin cambiarlos de orden.
fn fullest(mut used: Vec<u32>) -> Vec<u32> {
    while used.len() > RINGS {
        let least = (0..used.len()).min_by_key(|&i| used[i]).unwrap_or(0);
        used.remove(least);
    }
    used
}

/// "296 GB", o "1.8 TB" si no cabe en tres cifras.
fn size_text(gb: u32) -> String {
    if gb < 1000 { format!("{gb} GB") } else { format!("{:.1} TB", f64::from(gb) / 1024.0) }
}

fn percent(v: f32) -> u32 {
    (v.clamp(0.0, 1.0) * 100.0).round() as u32
}

/// Qué pastillas se enseñan.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Shown {
    pub(super) meters: Meters,
    pub(super) disk: bool,
    /// Los discos que no son el de Windows.
    pub(super) others: bool,
}

impl Shown {
    fn none(self) -> bool {
        self == Self::default()
    }

    /// Las que hay, de izquierda a derecha, con su sitio (izq, ancho) a
    /// escala 100 %.
    fn pills(self) -> impl Iterator<Item = (Pill, f32, f32)> {
        let all = [
            (Pill::Cpu, CPU_W, self.meters.cpu()),
            (Pill::Ram, RAM_W, self.meters.ram()),
            (Pill::Others, OTHERS_W, self.others),
            (Pill::Disk, DISK_W, self.disk),
        ];
        let mut x = 0.0;
        all.into_iter().filter(|p| p.2).map(move |(pill, w, _)| {
            let at = x;
            x += w + GAP;
            (pill, at, w)
        })
    }

    /// Ancho de la ventana a escala 100 %.
    fn width(self) -> f32 {
        self.pills().last().map_or(0.0, |(_, x, w)| x + w)
    }

    /// La pastilla bajo `x` (a escala 100 %).
    fn at(self, x: f32) -> Option<Pill> {
        self.pills().find(|(_, l, w)| (*l..l + w).contains(&x)).map(|p| p.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pill {
    Cpu,
    Ram,
    Others,
    Disk,
}

/// Todo lo que decide qué se ve: si no cambia, no se repinta.
#[derive(Clone, PartialEq, Debug)]
struct Look {
    shown: Shown,
    cpu: u32,
    /// Alturas de la gráfica en píxeles.
    spark: [u8; HISTORY],
    ram: (u32, u32),
    disk: (u32, u32),
    others: Vec<u32>,
    light: bool,
    accent: [u32; 3],
    size: (i32, i32),
    pos: (i32, i32),
}

pub(super) struct Stats {
    surf: Surface,
    shown: Shown,
    scale: f32,
    pos: (i32, i32),
    owner: HWND,
    before: Option<Times>,
    /// De la más vieja a la más nueva.
    history: [f32; HISTORY],
    ram: (u32, u32),
    disk: (u32, u32),
    /// % ocupado de cada uno de los otros discos.
    others: Vec<u32>,
    /// Lecturas que faltan para volver a mirar los discos.
    disk_in: u32,
    /// Lo último pintado; `None` si la ventana está escondida.
    look: Option<Look>,
    listening: bool,
    screen_off: bool,
    locked: bool,
}

impl Stats {
    /// Crea la ventana, escondida y sin temporizador.
    pub(super) unsafe fn new(hinst: HINSTANCE, gfx: &Gfx) -> Option<Self> {
        let class = w!("MusicRGStats");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            ..Default::default()
        });
        let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        let title = w!("RG Tools - CPU, RAM and disks");
        let hwnd = CreateWindowExW(ex, class, title, WS_POPUP, 0, 0, 1, 1, None, None, Some(hinst), None).ok()?;
        Self::on(hwnd, gfx)
    }

    unsafe fn on(hwnd: HWND, gfx: &Gfx) -> Option<Self> {
        Some(Self {
            surf: Surface::new(hwnd, gfx)?,
            shown: Shown::default(),
            scale: 1.0,
            pos: (0, 0),
            owner: HWND::default(),
            before: None,
            history: [0.0; HISTORY],
            ram: (0, 0),
            disk: (0, 0),
            others: Vec::new(),
            disk_in: 0,
            look: None,
            listening: false,
            screen_off: false,
            locked: false,
        })
    }

    pub(super) unsafe fn set(&mut self, shown: Shown, gfx: &Gfx, theme: &Theme, widget: bool) {
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        if !shown.none() && !self.listening {
            // Avisos de pantalla apagada y de sesión bloqueada, para no
            // trabajar cuando nadie mira. Duran lo que la ventana.
            self.listening = true;
            let h = self.surf.hwnd;
            let _ = RegisterPowerSettingNotification(
                HANDLE(h.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            );
            let _ = WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION);
        }
        self.wake(gfx, theme, widget);
    }

    /// Arranca o para, según haya algo que enseñar y alguien delante.
    unsafe fn wake(&mut self, gfx: &Gfx, theme: &Theme, widget: bool) {
        // Lo que pasó mientras dormía no cuenta para la próxima lectura.
        self.before = None;
        self.disk_in = 0;
        if self.shown.none() || self.screen_off || self.locked {
            let _ = KillTimer(Some(self.surf.hwnd), T_SAMPLE);
            self.hide();
        } else {
            self.sample(gfx, theme, widget);
        }
    }

    unsafe fn hide(&mut self) {
        if self.look.take().is_some() {
            let _ = ShowWindow(self.surf.hwnd, SW_HIDE);
        }
    }

    /// Una lectura; deja puesto el temporizador de la siguiente.
    unsafe fn sample(&mut self, gfx: &Gfx, theme: &Theme, widget: bool) {
        let free = taskbar().is_some_and(|tb| !fullscreen_busy(tb.hwnd));
        let (every, slack) = if free { (EVERY, SLACK) } else { (BUSY, SLACK) };
        SetCoalescableTimer(Some(self.surf.hwnd), T_SAMPLE, every, None, slack);
        if !free {
            self.before = None;
            self.hide();
            return;
        }
        if self.shown.meters.cpu() {
            let now = Times::now();
            if let Some(v) = now.zip(self.before).and_then(|(n, b)| n.busy_since(b)) {
                self.history.rotate_left(1);
                self.history[HISTORY - 1] = v;
            }
            self.before = now;
        }
        if self.shown.meters.ram() {
            self.ram = memory().unwrap_or(self.ram);
        }
        if self.shown.disk || self.shown.others {
            if self.disk_in == 0 {
                if self.shown.disk {
                    self.disk = space(&system_drive()).unwrap_or(self.disk);
                }
                if self.shown.others {
                    self.others = other_disks();
                }
                self.disk_in = DISK_EVERY;
            }
            self.disk_in -= 1;
        }
        self.show(gfx, theme, widget);
    }

    /// Las pastillas que tienen algo que enseñar: sin otros discos, la suya no
    /// sale.
    fn visible(&self) -> Shown {
        Shown { others: self.shown.others && !self.others.is_empty(), ..self.shown }
    }

    /// Coloca la ventana y la repinta, solo si algo se ve distinto.
    pub(super) unsafe fn refresh(&mut self, gfx: &Gfx, theme: &Theme, widget: bool) {
        if self.look.is_some() {
            self.show(gfx, theme, widget);
        }
    }

    unsafe fn show(&mut self, gfx: &Gfx, theme: &Theme, widget: bool) {
        let shown = self.visible();
        let Some(tb) = taskbar().filter(|_| !shown.none()) else { return self.hide() };
        let s = tb.scale;
        self.scale = s;
        let w = (shown.width() * s).round() as i32;
        self.surf.resize(w, tb.rect.bottom - tb.rect.top);
        // Con los iconos a la izquierda, el widget de música ya está junto al
        // área de notificación: se le deja su sitio entero, suene algo o no.
        let left_aligned = reg_dword(ADVANCED, w!("TaskbarAl")) == Some(0);
        let taken = if left_aligned && widget { crate::mixer::W + MARGIN } else { 0.0 };
        self.pos = (tray_left(&tb) - w - ((MARGIN + taken) * s) as i32, tb.rect.top);
        if self.owner != tb.hwnd {
            SetWindowLongPtrW(self.surf.hwnd, GWLP_HWNDPARENT, tb.hwnd.0 as isize);
            self.owner = tb.hwnd;
        }
        let look = self.now(theme);
        if self.look.as_ref() != Some(&look) {
            self.draw(gfx, theme);
            self.surf.present(self.pos.0, self.pos.1, 1.0);
            if self.look.replace(look).is_none() {
                let _ = ShowWindow(self.surf.hwnd, SW_SHOWNOACTIVATE);
            }
        }
        raise(self.surf.hwnd, tb.hwnd);
    }

    fn now(&self, theme: &Theme) -> Look {
        let (cpu, ram) = (self.shown.meters.cpu(), self.shown.meters.ram());
        let a = theme.accent;
        Look {
            shown: self.visible(),
            cpu: if cpu { percent(self.history[HISTORY - 1]) } else { 0 },
            spark: if cpu { self.history.map(|v| (v * SPARK_H * self.scale).round() as u8) } else { [0; HISTORY] },
            ram: if ram { self.ram } else { (0, 0) },
            disk: if self.shown.disk { self.disk } else { (0, 0) },
            others: if self.shown.others { self.others.clone() } else { Vec::new() },
            light: theme.light,
            accent: [a.r, a.g, a.b].map(f32::to_bits),
            size: (self.surf.w, self.surf.h),
            pos: self.pos,
        }
    }

    unsafe fn draw(&self, gfx: &Gfx, theme: &Theme) {
        let rt = &self.surf.rt;
        rt.BeginDraw();
        rt.Clear(Some(&rgba(0, 0.0)));
        for (pill, x, _) in self.visible().pills() {
            let x = x * self.scale;
            match pill {
                Pill::Cpu => self.draw_cpu(gfx, theme, x),
                Pill::Ram => self.draw_ram(gfx, theme, x),
                Pill::Others => self.draw_others(gfx, theme, x),
                Pill::Disk => self.draw_disk(gfx, theme, x),
            }
        }
        let _ = rt.EndDraw(None, None);
    }

    /// Fondo de una pastilla. Devuelve el centro vertical.
    unsafe fn pill(&self, theme: &Theme, x: f32, w: f32) -> f32 {
        let s = self.scale;
        let cy = self.surf.h as f32 / 2.0;
        let r = PILL_H * s / 2.0;
        let edge = rrect(x + 0.5, cy - r + 0.5, x + w * s - 0.5, cy + r - 0.5, r - 0.5);
        self.surf.fill(&edge, rgba(theme.fg(), 0.09));
        let line = rgba(theme.fg(), 0.12);
        self.surf.brush.SetColor(&raw const line);
        self.surf.rt.DrawRoundedRectangle(&raw const edge, &self.surf.brush, 1.0, None);
        cy
    }

    /// Texto centrado en vertical; devuelve dónde acaba.
    unsafe fn label(&self, gfx: &Gfx, text: &str, bold: bool, x: f32, cy: f32, c: D2D1_COLOR_F) -> f32 {
        let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        let Some(t) = gfx.layout(text, &gfx.ui, 12.0 * self.scale, weight, 200.0 * self.scale) else { return x };
        self.surf.text(&t, x, cy - 8.5 * self.scale, c);
        x + text_width(&t)
    }

    unsafe fn draw_cpu(&self, gfx: &Gfx, theme: &Theme, x: f32) {
        let s = self.scale;
        let cy = self.pill(theme, x, CPU_W);
        let dim = rgba(theme.fg(), 0.7);
        // Un chip: caja, núcleo y dos patas por lado.
        let cx = x + 19.0 * s;
        self.frame(cx, cy, 5.0, 5.0, dim);
        self.surf.fill(&rrect(cx - 2.0 * s, cy - 2.0 * s, cx + 2.0 * s, cy + 2.0 * s, 0.8 * s), dim);
        for d in [-2.0, 2.0] {
            for side in [-1.0, 1.0] {
                let (near, far) = (side * 5.5, side * 7.5);
                self.line((cx + d * s, cy + near * s), (cx + d * s, cy + far * s), 1.1, dim);
                self.line((cx + near * s, cy + d * s), (cx + far * s, cy + d * s), 1.1, dim);
            }
        }
        let pct = format!("{}%", percent(self.history[HISTORY - 1]));
        self.label(gfx, &pct, true, x + 33.0 * s, cy, rgba(theme.fg(), 0.95));
        let left = x + (CPU_W - 13.0 - SPARK_W) * s;
        let pts: Vec<Vector2> = (self.history.iter().enumerate())
            .map(|(i, v)| Vector2 {
                X: left + SPARK_W * s * i as f32 / (HISTORY - 1) as f32,
                Y: cy + (0.5 - v.clamp(0.0, 1.0)) * SPARK_H * s,
            })
            .collect();
        self.stroke(gfx, &pts, 1.5, theme.accent);
    }

    unsafe fn draw_ram(&self, gfx: &Gfx, theme: &Theme, x: f32) {
        let s = self.scale;
        let cy = self.pill(theme, x, RAM_W);
        let (pct, gb) = self.ram;
        let cx = x + 20.0 * s;
        self.ring(gfx, theme, (cx, cy, 10.0), pct, HIGH);
        // Un módulo de memoria: caja y tres patas.
        let dim = rgba(theme.fg(), 0.7);
        self.frame(cx, cy - 0.7 * s, 4.5, 2.4, dim);
        for d in [-2.5, 0.0, 2.5] {
            self.line((cx + d * s, cy + 2.0 * s), (cx + d * s, cy + 3.6 * s), 1.0, dim);
        }
        let end = self.label(gfx, &format!("{pct}%"), true, x + 37.0 * s, cy, rgba(theme.fg(), 0.95));
        self.label(gfx, &format!("{}.{} GB", gb / 10, gb % 10), false, end + 5.0 * s, cy, rgba(theme.fg(), 0.65));
    }

    unsafe fn draw_disk(&self, gfx: &Gfx, theme: &Theme, x: f32) {
        let s = self.scale;
        let cy = self.pill(theme, x, DISK_W);
        let (used, free) = self.disk;
        let cx = x + 20.0 * s;
        self.ring(gfx, theme, (cx, cy, 10.0), used, FULL);
        // Un disco: caja con su ranura.
        let dim = rgba(theme.fg(), 0.7);
        self.frame(cx, cy, 5.0, 2.8, dim);
        self.line((cx - 2.5 * s, cy), (cx + 2.5 * s, cy), 1.1, dim);
        let end = self.label(gfx, &size_text(free), true, x + 37.0 * s, cy, rgba(theme.fg(), 0.95));
        self.label(gfx, "free", false, end + 5.0 * s, cy, rgba(theme.fg(), 0.65));
    }

    /// Un anillo por disco, el primero por fuera, cada uno en un tono vecino
    /// del acento.
    unsafe fn draw_others(&self, gfx: &Gfx, theme: &Theme, x: f32) {
        let cy = self.pill(theme, x, OTHERS_W);
        let cx = x + OTHERS_W / 2.0 * self.scale;
        for (i, used) in self.others.iter().enumerate() {
            let c = rgba(crate::art::kin(hex(theme.accent), i), 1.0);
            self.arc_of(gfx, theme, (cx, cy, 11.5 - 3.8 * i as f32), *used, c);
        }
    }

    /// Anillo con `pct` lleno y radio `r` (a escala 100 %); desde `warn`, en
    /// naranja.
    unsafe fn ring(&self, gfx: &Gfx, theme: &Theme, (cx, cy, r): (f32, f32, f32), pct: u32, warn: u32) {
        let c = if pct >= warn { rgba(WARN, 1.0) } else { theme.accent };
        self.arc_of(gfx, theme, (cx, cy, r), pct, c);
    }

    unsafe fn arc_of(&self, gfx: &Gfx, theme: &Theme, (cx, cy, r): (f32, f32, f32), pct: u32, c: D2D1_COLOR_F) {
        let r = r * self.scale;
        self.stroke(gfx, &arc(cx, cy, r, 1.0), 2.4, rgba(theme.fg(), 0.15));
        self.stroke(gfx, &arc(cx, cy, r, pct as f32 / 100.0), 2.4, c);
    }

    /// Caja de `2w` × `2h` (a escala 100 %) sin relleno.
    unsafe fn frame(&self, cx: f32, cy: f32, w: f32, h: f32, c: D2D1_COLOR_F) {
        let s = self.scale;
        self.surf.brush.SetColor(&raw const c);
        let r = rrect(cx - w * s, cy - h * s, cx + w * s, cy + h * s, 1.4 * s);
        self.surf.rt.DrawRoundedRectangle(&raw const r, &self.surf.brush, 1.2 * s, None);
    }

    unsafe fn line(&self, a: (f32, f32), b: (f32, f32), w: f32, c: D2D1_COLOR_F) {
        self.surf.brush.SetColor(&raw const c);
        let v = |p: (f32, f32)| Vector2 { X: p.0, Y: p.1 };
        self.surf.rt.DrawLine(v(a), v(b), &self.surf.brush, w * self.scale, None);
    }

    /// Línea abierta por `pts`, de una sola pieza.
    unsafe fn stroke(&self, gfx: &Gfx, pts: &[Vector2], w: f32, c: D2D1_COLOR_F) {
        let [first, rest @ ..] = pts else { return };
        let Ok(path) = gfx.d2d.CreatePathGeometry() else { return };
        let Ok(sink) = path.Open() else { return };
        sink.BeginFigure(*first, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddLines(rest);
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        if sink.Close().is_ok() {
            self.surf.brush.SetColor(&raw const c);
            self.surf.rt.DrawGeometry(&path, &self.surf.brush, w * self.scale, None);
        }
    }

    unsafe fn on_msg(&mut self, gfx: &Gfx, theme: &Theme, widget: bool, m: u32, wp: WPARAM, lp: LPARAM) {
        match m {
            WM_TIMER => self.sample(gfx, theme, widget),
            WM_POWERBROADCAST if wp.0 == PBT_POWERSETTINGCHANGE as usize && lp.0 != 0 => {
                // SAFETY: con `PBT_POWERSETTINGCHANGE`, `lparam` apunta a un
                // `POWERBROADCAST_SETTING` válido mientras dura el mensaje.
                let p = &*(lp.0 as *const POWERBROADCAST_SETTING);
                // 0 = apagada, 1 = encendida, 2 = atenuada.
                let off = p.Data[0] == 0;
                if p.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && off != self.screen_off {
                    self.screen_off = off;
                    self.wake(gfx, theme, widget);
                }
            }
            WM_WTSSESSION_CHANGE if matches!(wp.0 as u32, WTS_SESSION_LOCK | WTS_SESSION_UNLOCK) => {
                self.locked = wp.0 as u32 == WTS_SESSION_LOCK;
                self.wake(gfx, theme, widget);
            }
            _ => {}
        }
    }
}

/// 0xRRGGBB de un color de Direct2D.
fn hex(c: D2D1_COLOR_F) -> u32 {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    q(c.r) << 16 | q(c.g) << 8 | q(c.b)
}

/// Arco desde arriba, en el sentido del reloj; `part` = 1 es la vuelta entera.
fn arc(cx: f32, cy: f32, r: f32, part: f32) -> Vec<Vector2> {
    let n = (part.clamp(0.0, 1.0) * 64.0).ceil().max(1.0) as usize;
    (0..=n)
        .map(|i| {
            let (sin, cos) = (std::f32::consts::TAU * part * i as f32 / n as f32).sin_cos();
            Vector2 { X: cx + r * sin, Y: cy - r * cos }
        })
        .collect()
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP => {
            let x = super::mouse_xy(lp).0;
            // CPU y RAM, el Administrador de tareas; el disco, su carpeta; los
            // otros, "Este equipo", que los enseña todos.
            let what = match with_state(|s| s.stats.visible().at(x / s.stats.scale)).flatten() {
                Some(Pill::Disk) => format!("{}\\", system_drive()),
                Some(Pill::Others) => "shell:MyComputerFolder".into(),
                Some(_) => "taskmgr.exe".into(),
                None => return LRESULT(0),
            };
            // En otro hilo: abrir un programa puede tardar.
            let _ = std::thread::Builder::new().name("rg-open".into()).spawn(move || {
                let what = HSTRING::from(what);
                // SAFETY: `what` vive toda la llamada; el resto de punteros, nulos.
                unsafe { ShellExecuteW(None, w!("open"), &what, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
            });
            return LRESULT(0);
        }
        WM_TIMER | WM_POWERBROADCAST | WM_WTSSESSION_CHANGE => {
            with_state(|s| s.stats.on_msg(&s.gfx, &s.theme, s.widget_on, m, wp, lp));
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
    fn cpu_is_the_part_that_was_not_idle() {
        let a = Times { idle: 100, total: 1000 };
        let at = |idle, total| Times { idle, total }.busy_since(a);
        assert_eq!(at(100, 2000).map(percent), Some(100));
        assert_eq!(at(1100, 2000).map(percent), Some(0));
        assert_eq!(at(690, 2000).map(percent), Some(41));
        // Sin tiempo entre medias, o con el reloj hacia atrás, no hay lectura.
        assert_eq!(at(100, 1000), None);
        assert_eq!(at(0, 900), None);
        // Más inactivo que total (redondeos de Windows): nunca negativo.
        assert_eq!(at(1200, 2000).map(percent), Some(0));
    }

    #[test]
    fn memory_reads_something_sensible() {
        assert_eq!(tenths_of_gb(27 << 30), 270);
        let (pct, gb) = memory().unwrap();
        assert!((1..=100).contains(&pct) && gb > 0);
    }

    #[test]
    fn disk_reads_and_writes_short() {
        let (used, _) = space(&system_drive()).unwrap();
        assert!((1..=100).contains(&used));
        assert_eq!([size_text(296), size_text(999), size_text(1843)], ["296 GB", "999 GB", "1.8 TB"]);
    }

    /// El de Windows no está entre los otros, y si hay más de los que caben
    /// quedan los más llenos en su orden.
    #[test]
    fn other_disks_leave_out_the_windows_one() {
        let fixed = fixed_drives().len();
        let others = other_disks();
        assert!(others.len() <= RINGS.min(fixed.saturating_sub(1)));
        assert!(others.iter().all(|u| *u <= 100));
        assert_eq!(space("no es un disco"), None);
        assert_eq!(fullest(vec![91, 75]), [91, 75]);
        assert_eq!(fullest(vec![10, 91, 5, 75]), [10, 91, 75]);
    }

    /// Sin otros discos, su pastilla no deja un círculo vacío.
    #[test]
    fn without_other_disks_there_is_no_pill() {
        // SAFETY: todo se crea, se usa y se suelta en este hilo.
        unsafe {
            let gfx = Gfx::new().unwrap();
            let mut st = Stats::on(HWND::default(), &gfx).unwrap();
            st.shown.others = true;
            assert!(st.visible().none());
            st.others = vec![91, 75];
            assert_eq!(st.visible().at(1.0), Some(Pill::Others));
        }
    }

    #[test]
    fn a_click_lands_on_the_pill_under_it() {
        let all = Shown { meters: Meters::Both, disk: true, others: true };
        assert_eq!(all.at(5.0), Some(Pill::Cpu));
        assert_eq!(all.at(CPU_W + 1.0), None);
        assert_eq!(all.at(CPU_W + GAP + 1.0), Some(Pill::Ram));
        assert_eq!(all.at(CPU_W + RAM_W + 2.0 * GAP + 1.0), Some(Pill::Others));
        assert_eq!(all.at(all.width() - 1.0), Some(Pill::Disk));
        let only = Shown { meters: Meters::Off, disk: true, others: false };
        assert!(!only.none() && only.at(1.0) == Some(Pill::Disk));
        assert!((only.width() - DISK_W).abs() < 0.01 && Shown::default().none());
    }

    #[test]
    fn the_ring_starts_on_top_and_closes() {
        let near = |p: Vector2, x: f32, y: f32| (p.X - x).abs() < 0.01 && (p.Y - y).abs() < 0.01;
        let full = arc(0.0, 0.0, 10.0, 1.0);
        assert!(near(full[0], 0.0, -10.0) && near(*full.last().unwrap(), 0.0, -10.0));
        assert!(near(*arc(0.0, 0.0, 10.0, 0.25).last().unwrap(), 10.0, 0.0));
        assert!(arc(0.0, 0.0, 10.0, 0.0).iter().all(|p| near(*p, 0.0, -10.0)));
    }

    /// Los textos más anchos caben en su pastilla sin tocar lo de al lado, y
    /// lo que no se ve no provoca un repintado.
    #[test]
    fn texts_fit_and_only_visible_changes_repaint() {
        // SAFETY: todo se crea, se usa y se suelta en este hilo.
        unsafe {
            let gfx = Gfx::new().unwrap();
            let wide = |t: &str, w| text_width(&gfx.layout(t, &gfx.ui, 12.0, w, 200.0).unwrap());
            assert!(33.0 + wide("100%", DWRITE_FONT_WEIGHT_SEMI_BOLD) <= CPU_W - 13.0 - SPARK_W);
            let ram = wide("88%", DWRITE_FONT_WEIGHT_SEMI_BOLD) + 5.0 + wide("127.8 GB", DWRITE_FONT_WEIGHT_NORMAL);
            assert!(37.0 + ram <= RAM_W - 6.0, "{ram}");

            let theme = Theme::with(false);
            let mut st = Stats::on(HWND::default(), &gfx).unwrap();
            let disk = wide("999 GB", DWRITE_FONT_WEIGHT_SEMI_BOLD) + 5.0 + wide("free", DWRITE_FONT_WEIGHT_NORMAL);
            assert!(37.0 + disk <= DISK_W - 6.0, "{disk}");
            st.shown.meters = Meters::Cpu;
            let was = st.now(&theme);
            st.ram = (50, 80);
            st.disk = (50, 80);
            st.others = vec![50];
            assert_eq!(st.now(&theme), was);
            st.history[HISTORY - 1] = 0.5;
            assert_ne!(st.now(&theme), was);
        }
    }

    /// En la barra de tareas de verdad durante `RG_STATS_LIVE` segundos:
    /// enseña las cuatro pastillas y dice cuánta CPU gasta el proceso.
    #[test]
    #[ignore = "abre una ventana; mide el consumo"]
    fn live() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let Some(secs) = std::env::var("RG_STATS_LIVE").ok().and_then(|v| v.parse::<u64>().ok()) else { return };
        let spent = || {
            let mut t = [FILETIME::default(); 4];
            let [a, b, k, u] = &mut t;
            // SAFETY: cuatro variables locales y el proceso actual.
            unsafe { GetProcessTimes(GetCurrentProcess(), a, b, k, u) }.unwrap();
            f64::from(k.dwLowDateTime) / 1e7 + f64::from(u.dwLowDateTime) / 1e7
        };
        let ov = crate::overlay::Overlay::spawn(false, false, false, |_| {});
        ov.set_meters(Meters::Both, true, true);
        std::thread::sleep(std::time::Duration::from_secs(3));
        let (t0, at) = (spent(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_secs(secs));
        let (cpu, wall) = (spent() - t0, at.elapsed().as_secs_f64());
        let cores = std::thread::available_parallelism().unwrap().get() as f64;
        println!(
            "CPU {:.1} ms en {wall:.0} s = {:.4} % de un núcleo, {:.5} % del PC",
            cpu * 1000.0,
            cpu / wall * 100.0,
            cpu / wall / cores * 100.0
        );
    }
}
