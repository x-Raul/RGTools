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

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING};
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{w, HSTRING, PCWSTR};
use windows_numerics::Vector2;

use super::dock::{self, WM_DOCK};
use super::{embed, fullscreen_busy, left_offset, raise, reg_dword, rgba, rrect, taskbar, text_width, tray_left, with_state};
use super::{ADVANCED, IN_BAR};
use super::{Gfx, Surface, Theme};
use crate::search::fixed_drives;
use crate::settings::Meters;

const T_SAMPLE: usize = 1;
/// Un clic en la RAM espera a ver si es doble.
const T_CLICK: usize = 2;
/// Fotogramas de la entrada y del barrido de la limpieza, solo mientras duran.
const T_SWEEP: usize = 3;
const FRAME: u32 = 16;
/// Lo que tardan en salir las pastillas, con los anillos llenándose (s).
const INTRO: f32 = 0.7;
/// Lo que dura el barrido entero (s).
const SWEEP: f32 = 2.6;
/// Cuándo (0-1) acaba de pasar la luz: ahí se lee la RAM que queda.
const SWEPT: f32 = 0.47;
/// Entre lecturas, y cuánto puede retrasarlas Windows para agruparlas.
const EVERY: u32 = 2000;
const SLACK: u32 = 500;
/// Con algo a pantalla completa.
const BUSY: u32 = 5000;

/// Lecturas en la gráfica (con `EVERY`, los últimos 48 s).
const HISTORY: usize = 24;
/// Desde este % de RAM el anillo avisa en ámbar.
const HIGH: u32 = 80;
pub(super) const WARN: u32 = 0x00ff_8a3d;
/// El aviso de los medidores, en barra oscura y en clara. Lo demás no lleva
/// color: así, si algo lo tiene, es que hay que mirarlo.
const AMBER: [u32; 2] = [0x00ff_c069, 0x00b3_6200];
/// Y desde este % de disco ocupado.
const FULL: u32 = 90;
/// El disco cambia despacio: se mira una de cada tantas lecturas (30 s).
const DISK_EVERY: u32 = 15;

// Medidas a escala 100 %.
const PILL_H: f32 = 34.0;
/// Esquinas como las de los botones de la barra.
const PILL_R: f32 = 8.0;
const CPU_W: f32 = 132.0;
const RAM_W: f32 = 134.0;
const DISK_W: f32 = 128.0;
/// La de los otros discos es cuadrada.
const OTHERS_W: f32 = PILL_H;
/// Columnas que caben en ella.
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

    /// Coloca las pastillas en los dos huecos, dados como (inicio, fin) en la
    /// barra. Las de la izquierda, pegadas a su inicio; las de la derecha, a su
    /// fin.
    fn dock(self, left: (f32, f32), right: (f32, f32)) -> Spots {
        let mut all: Spots = self.pills().collect();
        let widths: Vec<f32> = all.iter().map(|p| p.2).collect();
        let (l, r) = dock::split(&widths, GAP, left.1 - left.0, right.1 - right.0);
        all.truncate(l + r);
        let mut x = left.0;
        for p in &mut all[..l] {
            p.1 = x;
            x += p.2 + GAP;
        }
        let mut x = right.1;
        for p in all[l..].iter_mut().rev() {
            x -= p.2;
            p.1 = x;
            x -= GAP;
        }
        all
    }
}

/// Dónde va cada pastilla: (cuál, izquierda, ancho), a escala 100 %.
type Spots = Vec<(Pill, f32, f32)>;

/// La pastilla bajo `x`.
fn at(spots: &[(Pill, f32, f32)], x: f32) -> Option<Pill> {
    spots.iter().find(|(_, l, w)| (*l..l + w).contains(&x)).map(|p| p.0)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pill {
    Cpu,
    Ram,
    Others,
    Disk,
}

/// Limpieza en marcha: una franja de luz borra el número de la RAM, sale lo que
/// se ha liberado y vuelve el número nuevo.
struct Sweep {
    at: Instant,
    /// La RAM antes de limpiar.
    from: (u32, u32),
    /// Ya se leyó la de después.
    read: bool,
}

/// Lo que se ve del barrido en un momento.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SweepPose {
    /// Por dónde va la luz, de 0 (izquierda) a 1 (ya fuera por la derecha).
    beam: f32,
    /// Opacidad de lo liberado y del número nuevo.
    freed: f32,
    new: f32,
    /// Lo que ha bajado el anillo (0-1).
    drop: f32,
}

impl SweepPose {
    /// `t`: 0-1.
    fn at(t: f32) -> Self {
        let seg = |a: f32, b: f32| ((t - a) / (b - a)).clamp(0.0, 1.0);
        let x = seg(0.02, SWEPT);
        let beam = if x < 0.5 { 4.0 * x * x * x } else { 1.0 - (2.0 - 2.0 * x).powi(3) / 2.0 };
        Self {
            beam,
            freed: seg(0.49, 0.55).min(1.0 - seg(0.79, 0.85)),
            new: seg(0.86, 0.93),
            drop: 1.0 - (1.0 - seg(0.49, 0.75)).powi(3),
        }
    }
}

/// "−1.6 GB", o "Clean" si la RAM no ha bajado.
fn freed_text(from: u32, to: u32) -> String {
    match from.saturating_sub(to) {
        0 => "Clean".into(),
        gb => format!("\u{2212}{}.{} GB", gb / 10, gb % 10),
    }
}

/// Si Windows tiene puestas las animaciones.
fn animations() -> bool {
    let mut on = windows::core::BOOL(1);
    // SAFETY: `on` es local y es lo que rellena `SPI_GETCLIENTAREAANIMATION`.
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    on.as_bool()
}

/// Todo lo que decide qué se ve: si no cambia, no se repinta.
#[derive(Clone, PartialEq, Debug)]
struct Look {
    spots: Spots,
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

const CLASS: PCWSTR = w!("MusicRGStats");

/// La ventana, escondida y aún fuera de la barra.
unsafe fn window(hinst: HINSTANCE) -> Option<HWND> {
    let title = w!("RG Tools - CPU, RAM and disks");
    CreateWindowExW(IN_BAR, CLASS, title, WS_POPUP, 0, 0, 1, 1, None, None, Some(hinst), None).ok()
}

pub(super) struct Stats {
    surf: Surface,
    shown: Shown,
    /// Las que se ven, desde el borde izquierdo de la ventana.
    spots: Spots,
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
    sweep: Option<Sweep>,
    /// Están saliendo: desde cuándo.
    born: Option<Instant>,
}

impl Stats {
    /// Crea la ventana, escondida y sin temporizador.
    pub(super) unsafe fn new(hinst: HINSTANCE, gfx: &Gfx) -> Option<Self> {
        RegisterClassW(&WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            ..Default::default()
        });
        Self::on(window(hinst)?, gfx)
    }

    /// Hay otra barra de tareas: la ventana murió con la anterior.
    pub(super) unsafe fn bar_reborn(&mut self, gfx: &Gfx, theme: &Theme, widget: bool) {
        if IsWindow(Some(self.surf.hwnd)).as_bool() {
            return;
        }
        let Some(h) = GetModuleHandleW(None).ok().and_then(|i| window(i.into())) else { return };
        self.surf.hwnd = h;
        self.owner = HWND::default();
        (self.look, self.sweep, self.born) = (None, None, None);
        if self.listening {
            self.listen();
        }
        self.wake(gfx, theme, widget);
    }

    unsafe fn on(hwnd: HWND, gfx: &Gfx) -> Option<Self> {
        Some(Self {
            surf: Surface::new(hwnd, gfx)?,
            shown: Shown::default(),
            spots: Vec::new(),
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
            sweep: None,
            born: None,
        })
    }

    pub(super) unsafe fn set(&mut self, shown: Shown, gfx: &Gfx, theme: &Theme, widget: bool) {
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        if !shown.none() && !self.listening {
            self.listening = true;
            self.listen();
        }
        self.wake(gfx, theme, widget);
    }

    /// Avisos de pantalla apagada y de sesión bloqueada, para no trabajar cuando
    /// nadie mira. Duran lo que la ventana.
    unsafe fn listen(&self) {
        let h = self.surf.hwnd;
        let _ = RegisterPowerSettingNotification(HANDLE(h.0), &GUID_CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE);
        let _ = WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION);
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

    /// Empieza el barrido. Sin animaciones en Windows, va directo a lo
    /// liberado.
    unsafe fn sweep(&mut self) {
        let skip = if animations() { 0.0 } else { SWEEP * SWEPT };
        let now = Instant::now();
        let at = now.checked_sub(std::time::Duration::from_secs_f32(skip)).unwrap_or(now);
        self.sweep = Some(Sweep { at, from: self.ram, read: false });
        SetTimer(Some(self.surf.hwnd), T_SWEEP, FRAME, None);
    }

    /// Cuánto han salido (0-1): frena al llegar.
    fn grown(&self) -> f32 {
        self.born.map_or(1.0, |t| 1.0 - (1.0 - (t.elapsed().as_secs_f32() / INTRO).min(1.0)).powi(3))
    }

    unsafe fn present(&self) {
        self.surf.present(self.pos.0, self.pos.1, (self.grown() * 1.6).min(1.0));
    }

    /// Un fotograma de la entrada o del barrido.
    unsafe fn sweep_frame(&mut self, gfx: &Gfx, theme: &Theme) {
        let hidden = self.look.is_none();
        if let Some(sw) = &mut self.sweep {
            let t = sw.at.elapsed().as_secs_f32() / SWEEP;
            if t >= SWEPT && !sw.read {
                sw.read = true;
                self.ram = memory().unwrap_or(self.ram);
            }
            if t >= 1.0 || hidden {
                self.sweep = None;
            }
        }
        self.born.take_if(|t| hidden || t.elapsed().as_secs_f32() >= INTRO);
        if self.sweep.is_none() && self.born.is_none() {
            let _ = KillTimer(Some(self.surf.hwnd), T_SWEEP);
        }
        if !hidden {
            self.draw(gfx, theme);
            self.present();
            self.look = Some(self.now(theme));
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
            // No se esconden: van con la barra, y si algo la tapa, las tapa.
            self.before = None;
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
        // En pleno barrido la lee él, cuando toca.
        if self.shown.meters.ram() && self.sweep.is_none() {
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
        if shown.none() {
            return self.hide();
        }
        // Barra oculta automáticamente: se van y vuelven con ella.
        let Some(tb) = taskbar() else { return };
        let s = tb.scale;
        self.scale = s;
        // Con los iconos a la izquierda, el widget de música ya está junto al
        // área de notificación: se le deja su sitio entero, suene algo o no.
        let left_aligned = reg_dword(ADVANCED, w!("TaskbarAl")) == Some(0);
        let widget = if widget { crate::mixer::W + MARGIN } else { 0.0 };
        let tray = tray_left(&tb);
        // En la barra, a escala 100 %.
        let along = |px: i32| (px - tb.rect.left) as f32 / s;
        let end = along(tray) - MARGIN - if left_aligned { widget } else { 0.0 };
        self.spots = match dock::icons(tb.hwnd, tray, self.surf.hwnd) {
            Some((from, to)) => {
                // Con los iconos a la izquierda, no hay hueco antes de ellos.
                let start = if left_aligned { f32::MAX } else { left_offset() + widget };
                shown.dock((start, along(from) - MARGIN), (along(to) + MARGIN, end))
            }
            // Aún no se sabe dónde están: el sitio de siempre.
            None => shown.dock((0.0, 0.0), (f32::MIN, end)),
        };
        let Some((&first, &last)) = self.spots.first().zip(self.spots.last()) else { return self.hide() };
        // Una sola ventana de la primera a la última. Entre las dos orillas es
        // transparente del todo: se ve y se pulsa lo que hay debajo.
        let x = (first.1 * s).round();
        for p in &mut self.spots {
            p.1 -= x / s;
        }
        self.surf.resize(((last.1 + last.2) * s - x).ceil() as i32, tb.rect.bottom - tb.rect.top);
        self.pos = (x as i32, 0);
        if self.owner != tb.hwnd {
            if !embed(self.surf.hwnd, tb.hwnd) {
                return self.hide();
            }
            self.owner = tb.hwnd;
            self.look = None;
        }
        let look = self.now(theme);
        if self.look.as_ref() != Some(&look) {
            if self.look.is_none() && animations() {
                self.born = Some(Instant::now());
                SetTimer(Some(self.surf.hwnd), T_SWEEP, FRAME, None);
            }
            self.draw(gfx, theme);
            self.present();
            if self.look.replace(look).is_none() {
                let _ = ShowWindow(self.surf.hwnd, SW_SHOWNOACTIVATE);
            }
        }
        raise(self.surf.hwnd);
    }

    fn now(&self, theme: &Theme) -> Look {
        let (cpu, ram) = (self.shown.meters.cpu(), self.shown.meters.ram());
        let a = theme.accent;
        Look {
            spots: self.spots.clone(),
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
        for &(pill, x, _) in &self.spots {
            let x = x * self.scale;
            match pill {
                Pill::Cpu => self.draw_cpu(gfx, theme, x),
                Pill::Ram => self.draw_ram(gfx, theme, x),
                Pill::Others => self.draw_others(theme, x),
                Pill::Disk => self.draw_disk(gfx, theme, x),
            }
        }
        let _ = rt.EndDraw(None, None);
    }

    /// Fondo de una pastilla: apenas un tono sobre la barra, sin borde. Devuelve
    /// el centro vertical.
    unsafe fn pill(&self, theme: &Theme, x: f32, w: f32) -> f32 {
        let s = self.scale;
        let cy = self.surf.h as f32 / 2.0;
        let r = PILL_H * s / 2.0;
        self.surf.fill(&rrect(x, cy - r, x + w * s, cy + r, PILL_R * s), rgba(theme.fg(), 0.06));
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
        self.area(gfx, &pts, cy + SPARK_H / 2.0 * s, rgba(theme.fg(), 0.1));
        self.stroke(gfx, &pts, 1.4, rgba(theme.fg(), 0.75));
    }

    unsafe fn draw_ram(&self, gfx: &Gfx, theme: &Theme, x: f32) {
        let s = self.scale;
        let cy = self.pill(theme, x, RAM_W);
        let sweep = self.sweep.as_ref().map(|w| (w.from, SweepPose::at(w.at.elapsed().as_secs_f32() / SWEEP)));
        let (pct, gb) = self.ram;
        let cx = x + 20.0 * s;
        let ring = sweep.map_or(pct, |(from, p)| (from.0 as f32 + (pct as f32 - from.0 as f32) * p.drop).round() as u32);
        self.ring(gfx, theme, (cx, cy, 10.0), ring, HIGH);
        // Un módulo de memoria: caja y tres patas.
        let dim = rgba(theme.fg(), 0.7);
        self.frame(cx, cy - 0.7 * s, 4.5, 2.4, dim);
        for d in [-2.5, 0.0, 2.5] {
            self.line((cx + d * s, cy + 2.0 * s), (cx + d * s, cy + 3.6 * s), 1.0, dim);
        }
        let Some((from, p)) = sweep else { return self.ram_text(gfx, theme, x, cy, (pct, gb), 1.0) };
        if p.beam < 1.0 {
            // Lo que la luz aún no ha tocado sigue ahí.
            let lx = x + (-6.0 + (RAM_W + 30.0) * p.beam) * s;
            let rest = D2D_RECT_F { left: lx, top: 0.0, right: (x + RAM_W * s).max(lx), bottom: self.surf.h as f32 };
            self.surf.rt.PushAxisAlignedClip(&raw const rest, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.ram_text(gfx, theme, x, cy, from, 1.0);
            self.surf.rt.PopAxisAlignedClip();
            self.beam(theme, x, cy, lx);
        }
        if p.freed > 0.0 {
            let c = D2D1_COLOR_F { a: p.freed, ..theme.accent };
            self.label(gfx, &freed_text(from.1, gb), true, x + 37.0 * s, cy, c);
        }
        if p.new > 0.0 {
            self.ram_text(gfx, theme, x, cy, (pct, gb), p.new);
        }
    }

    /// "43%  13.7 GB" con opacidad `k`.
    unsafe fn ram_text(&self, gfx: &Gfx, theme: &Theme, x: f32, cy: f32, (pct, gb): (u32, u32), k: f32) {
        let s = self.scale;
        let end = self.label(gfx, &format!("{pct}%"), true, x + 37.0 * s, cy, rgba(theme.fg(), 0.95 * k));
        let gb = format!("{}.{} GB", gb / 10, gb % 10);
        self.label(gfx, &gb, false, end + 5.0 * s, cy, rgba(theme.fg(), 0.65 * k));
    }

    /// La franja de luz en `lx`, con su estela detrás y motas delante, sin
    /// salirse de la pastilla que empieza en `x`.
    unsafe fn beam(&self, theme: &Theme, x: f32, cy: f32, lx: f32) {
        let s = self.scale;
        let r = PILL_H * s / 2.0 - 1.0;
        let (left, right) = (x + 1.0, x + RAM_W * s - 1.0);
        // Media altura de la pastilla en `px`: en las puntas es redonda.
        let half = |px: f32| {
            let d = (left + r - px).max(px - (right - r)).clamp(0.0, r);
            (r * r - d * d).sqrt()
        };
        let slice = |from: f32, w: f32, c: D2D1_COLOR_F| {
            let (a, b) = (from.max(left), (from + w).min(right));
            if a < b {
                let h = half(f32::midpoint(a, b));
                self.surf.fill(&rrect(a, cy - h, b, cy + h, 0.0), c);
            }
        };
        let tail = (30.0 * s).round() as i32;
        for i in 0..tail {
            let k = 1.0 - i as f32 / tail as f32;
            slice(lx.floor() - 1.0 - i as f32, 1.0, D2D1_COLOR_F { a: 0.5 * k * k, ..theme.accent });
        }
        // Blanca sobre oscuro; sobre claro, el acento: en negro no sería luz.
        let light = if theme.light { theme.accent } else { rgba(theme.fg(), 0.95) };
        slice(lx.floor(), (1.3 * s).max(1.0), light);
        // Las motas aparecen al entrar la luz.
        let come = ((lx - left) / (12.0 * s)).clamp(0.0, 1.0);
        for i in 0..12 {
            // Repartidas sin orden aparente, pero siempre igual.
            let (u, v) = ((i as f32 * 0.618).fract(), (i as f32 * 0.755 + 0.3).fract());
            let px = lx + (3.0 + 17.0 * u) * s;
            let py = cy + ((v - 0.5) * 22.0 + (lx / s * 0.25 + i as f32).sin() * 1.5) * s;
            if px < right && (py - cy).abs() < half(px) - s {
                let d = 0.9 * s;
                self.surf.fill(&rrect(px - d, py - d, px + d, py + d, d), D2D1_COLOR_F { a: 0.65 * (1.0 - u) * come, ..light });
            }
        }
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

    /// Una columna por disco, tan alta como lleno está.
    unsafe fn draw_others(&self, theme: &Theme, x: f32) {
        let s = self.scale;
        let cy = self.pill(theme, x, OTHERS_W);
        let (w, gap, h) = (4.0 * s, 3.0 * s, 16.0 * s);
        let n = self.others.len() as f32;
        let mut l = x + (OTHERS_W * s - n * w - (n - 1.0) * gap) / 2.0;
        for used in &self.others {
            let col = |top: f32| rrect(l, top, l + w, cy + h / 2.0, w / 2.0);
            self.surf.fill(&col(cy - h / 2.0), rgba(theme.fg(), 0.16));
            let part = (*used as f32 / 100.0 * self.grown() * h).max(w);
            self.surf.fill(&col(cy + h / 2.0 - part), tone(theme, *used, FULL));
            l += w + gap;
        }
    }

    /// Anillo con `pct` lleno y radio `r` (a escala 100 %).
    unsafe fn ring(&self, gfx: &Gfx, theme: &Theme, at: (f32, f32, f32), pct: u32, warn: u32) {
        self.arc_of(gfx, theme, at, pct, tone(theme, pct, warn));
    }

    unsafe fn arc_of(&self, gfx: &Gfx, theme: &Theme, (cx, cy, r): (f32, f32, f32), pct: u32, c: D2D1_COLOR_F) {
        let r = r * self.scale;
        self.stroke(gfx, &arc(cx, cy, r, 1.0), 2.2, rgba(theme.fg(), 0.14));
        self.stroke(gfx, &arc(cx, cy, r, pct as f32 / 100.0 * self.grown()), 2.2, c);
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
            self.surf.rt.DrawGeometry(&path, &self.surf.brush, w * self.scale, &gfx.round);
        }
    }

    /// Relleno entre la línea `pts` y `bottom`.
    unsafe fn area(&self, gfx: &Gfx, pts: &[Vector2], bottom: f32, c: D2D1_COLOR_F) {
        let [first, .., last] = pts else { return };
        let Ok(path) = gfx.d2d.CreatePathGeometry() else { return };
        let Ok(sink) = path.Open() else { return };
        sink.BeginFigure(Vector2 { X: first.X, Y: bottom }, D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLines(pts);
        sink.AddLine(Vector2 { X: last.X, Y: bottom });
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        if sink.Close().is_ok() {
            self.surf.brush.SetColor(&raw const c);
            self.surf.rt.FillGeometry(&path, &self.surf.brush, None);
        }
    }

    unsafe fn on_msg(&mut self, gfx: &Gfx, theme: &Theme, widget: bool, m: u32, wp: WPARAM, lp: LPARAM) {
        match m {
            WM_DOCK => self.refresh(gfx, theme, widget),
            WM_TIMER if wp.0 == T_SWEEP => self.sweep_frame(gfx, theme),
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

/// El color de un nivel: el del texto y, desde `warn`, ámbar.
fn tone(theme: &Theme, pct: u32, warn: u32) -> D2D1_COLOR_F {
    if pct >= warn { rgba(AMBER[usize::from(theme.light)], 1.0) } else { rgba(theme.fg(), 0.85) }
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

/// Qué hace el ratón en la pastilla de RAM.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RamClick {
    /// Clic derecho: el menú de limpieza.
    Menu,
    /// Doble clic: cerrarlo todo.
    CloseAll,
    /// Un clic: el Administrador de tareas, si no llega otro.
    Wait,
    Nothing,
}

/// `double`: este `WM_LBUTTONUP` es el que termina un doble clic.
fn ram_click(m: u32, double: bool) -> RamClick {
    match m {
        WM_RBUTTONUP => RamClick::Menu,
        WM_LBUTTONDBLCLK => RamClick::CloseAll,
        WM_LBUTTONUP if !double => RamClick::Wait,
        _ => RamClick::Nothing,
    }
}

/// Abre un programa o una carpeta, en otro hilo: puede tardar.
pub(super) fn open(what: String) {
    let _ = std::thread::Builder::new().name("rg-open".into()).spawn(move || {
        let what = HSTRING::from(what);
        // SAFETY: `what` vive toda la llamada; el resto de punteros, nulos.
        unsafe { ShellExecuteW(None, w!("open"), &what, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    });
}

/// Hubo un doble clic y aún no se ha soltado el botón.
static DOUBLE: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => DOUBLE.store(false, Ordering::Relaxed),
        WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONUP => {
            let x = super::mouse_xy(lp).0;
            let double = m == WM_LBUTTONUP && DOUBLE.swap(false, Ordering::Relaxed);
            let pill = with_state(|s| at(&s.stats.spots, x / s.stats.scale)).flatten();
            if pill == Some(Pill::Ram) {
                match ram_click(m, double) {
                    RamClick::Menu => crate::dev_clean::menu(),
                    RamClick::CloseAll => {
                        let _ = KillTimer(Some(h), T_CLICK);
                        DOUBLE.store(true, Ordering::Relaxed);
                        with_state(|s| s.stats.sweep());
                        crate::dev_clean::close_all();
                    }
                    RamClick::Wait => {
                        SetTimer(Some(h), T_CLICK, GetDoubleClickTime(), None);
                    }
                    RamClick::Nothing => {}
                }
            } else if m == WM_LBUTTONUP {
                // La CPU, el Administrador de tareas; el disco, su carpeta;
                // los otros, "Este equipo", que los enseña todos.
                match pill {
                    Some(Pill::Cpu) => open("taskmgr.exe".into()),
                    Some(Pill::Disk) => open(format!("{}\\", system_drive())),
                    Some(Pill::Others) => open("shell:MyComputerFolder".into()),
                    Some(Pill::Ram) | None => {}
                }
            }
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == T_CLICK => {
            let _ = KillTimer(Some(h), T_CLICK);
            open("taskmgr.exe".into());
            return LRESULT(0);
        }
        WM_DOCK | WM_TIMER | WM_POWERBROADCAST | WM_WTSSESSION_CHANGE => {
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
            let spots: Spots = st.visible().pills().collect();
            assert_eq!(at(&spots, 1.0), Some(Pill::Others));
        }
    }

    #[test]
    fn a_click_lands_on_the_pill_under_it() {
        let all = Shown { meters: Meters::Both, disk: true, others: true };
        let spots: Spots = all.pills().collect();
        assert_eq!(at(&spots, 5.0), Some(Pill::Cpu));
        assert_eq!(at(&spots, CPU_W + 1.0), None);
        assert_eq!(at(&spots, CPU_W + GAP + 1.0), Some(Pill::Ram));
        assert_eq!(at(&spots, CPU_W + RAM_W + 2.0 * GAP + 1.0), Some(Pill::Others));
        assert_eq!(at(&spots, CPU_W + RAM_W + OTHERS_W + 3.0 * GAP + 1.0), Some(Pill::Disk));
        let only = Shown { meters: Meters::Off, disk: true, others: false };
        let spots: Spots = only.pills().collect();
        assert!(!only.none() && at(&spots, 1.0) == Some(Pill::Disk));
        assert!(spots.len() == 1 && Shown::default().none());
    }

    /// Con las medidas de una barra de verdad, llena: la CPU no cabe a la
    /// derecha y pasa a la izquierda, tras el widget de música.
    #[test]
    fn pills_dock_on_both_sides_of_the_icons() {
        let all = Shown { meters: Meters::Both, disk: true, others: true };
        let (left, right) = ((358.0, 642.0), (1279.0, 1638.0));
        let s = all.dock(left, right);
        assert_eq!(s.iter().map(|p| p.0).collect::<Vec<_>>(), [Pill::Cpu, Pill::Ram, Pill::Others, Pill::Disk]);
        assert!((s[0].1 - 358.0).abs() < 0.01);
        assert!((s[3].1 + s[3].2 - 1638.0).abs() < 0.01);
        // Nada encima de los iconos, ni una pastilla sobre otra.
        assert!(s.iter().all(|p| p.1 + p.2 <= left.1 || p.1 >= right.0));
        assert!(s.windows(2).all(|p| p[0].1 + p[0].2 + GAP <= p[1].1 + 0.01));
        // Con pocos iconos, todas juntas a la derecha, como siempre.
        let s = all.dock(left, (1000.0, 1638.0));
        assert!((s[0].1 - (1638.0 - 446.0)).abs() < 0.01);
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

    #[test]
    fn the_sweep_ends_as_a_normal_pill_and_never_jumps() {
        let end = SweepPose::at(1.0);
        assert_eq!(end, SweepPose { beam: 1.0, freed: 0.0, new: 1.0, drop: 1.0 });
        assert_eq!(SweepPose::at(0.0), SweepPose { beam: 0.0, freed: 0.0, new: 0.0, drop: 0.0 });
        // Lo liberado sale cuando la RAM ya se ha vuelto a leer.
        assert!((SweepPose::at(SWEPT).beam - 1.0).abs() < 1e-3 && SweepPose::at(SWEPT).freed <= 0.0);
        let mut was = SweepPose::at(0.0);
        for i in 1..=1000 {
            let p = SweepPose::at(i as f32 / 1000.0);
            assert!((p.beam - was.beam).abs() < 0.02 && (p.freed - was.freed).abs() < 0.02);
            // Lo liberado y el número nuevo no se pisan.
            assert!(p.freed * p.new <= 0.0);
            was = p;
        }
        assert_eq!([freed_text(137, 121), freed_text(121, 122)], ["\u{2212}1.6 GB", "Clean"]);
    }

    /// Guarda en `RG_SHOTS` varios fotogramas del barrido, claro y oscuro.
    #[test]
    #[ignore = "guarda imágenes para mirarlas"]
    fn sweep_frames() {
        use windows::Win32::Graphics::Gdi::*;
        let Some(dir) = std::env::var_os("RG_SHOTS") else { return };
        // SAFETY: todo se crea, se usa y se suelta en este hilo; el búfer de
        // `GetDIBits` mide lo que dice la cabecera.
        unsafe {
            let gfx = Gfx::new().unwrap();
            for light in [false, true] {
                let theme = Theme::with(light);
                for pc in [0u16, 12, 20, 24, 28, 34, 60, 82, 95] {
                    let mut st = Stats::on(HWND::default(), &gfx).unwrap();
                    st.shown.meters = Meters::Ram;
                    st.scale = 2.0;
                    st.ram = (38, 121);
                    let ago = std::time::Duration::from_secs_f32(SWEEP * f32::from(pc) / 100.0);
                    let at = Instant::now().checked_sub(ago).unwrap();
                    st.sweep = Some(Sweep { at, from: (43, 137), read: true });
                    st.spots = st.visible().pills().collect();
                    st.surf.resize(268, 96);
                    st.draw(&gfx, &theme);
                    let mut bmi = BITMAPINFO::default();
                    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                    (bmi.bmiHeader.biWidth, bmi.bmiHeader.biHeight) = (268, -96);
                    (bmi.bmiHeader.biPlanes, bmi.bmiHeader.biBitCount) = (1, 32);
                    let mut buf = vec![0u8; 268 * 96 * 4];
                    let _ = GdiFlush();
                    let px = Some(buf.as_mut_ptr().cast());
                    GetDIBits(st.surf.dc, st.surf.bmp, 0, 96, px, &raw mut bmi, DIB_RGB_COLORS);
                    let name = format!("sweep-{}-{pc:02}.bgra", u8::from(light));
                    std::fs::write(std::path::Path::new(&dir).join(name), &buf).unwrap();
                }
            }
        }
    }

    /// Color solo para avisar.
    #[test]
    fn only_a_warning_has_colour() {
        for light in [false, true] {
            let t = Theme::with(light);
            let grey = |c: D2D1_COLOR_F| c.r.to_bits() == c.g.to_bits() && c.g.to_bits() == c.b.to_bits();
            assert!(grey(tone(&t, HIGH - 1, HIGH)) && !grey(tone(&t, HIGH, HIGH)));
        }
    }

    #[test]
    fn ram_clicks() {
        // Un doble clic llega como: soltar, doble, soltar.
        assert_eq!(ram_click(WM_LBUTTONUP, false), RamClick::Wait);
        assert_eq!(ram_click(WM_LBUTTONDBLCLK, false), RamClick::CloseAll);
        assert_eq!(ram_click(WM_LBUTTONUP, true), RamClick::Nothing);
        assert_eq!(ram_click(WM_RBUTTONUP, false), RamClick::Menu);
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
        // Con `RG_STATS_WIDGET`, también el widget de música, sonando.
        let widget = std::env::var_os("RG_STATS_WIDGET").is_some();
        let ov = crate::overlay::Overlay::spawn(widget, false, false, |_| {});
        ov.set_meters(Meters::Both, true, true);
        if widget {
            let (title, artist) = ("Song title".into(), "Artist".into());
            ov.now_playing(crate::overlay::NowPlaying { playing: true, title, artist, dur: 200.0, ..Default::default() });
        }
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
