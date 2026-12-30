//! El notch del buscador: la píldora negra que baja desde arriba, su sombra,
//! la cara, el botón de la voz y la onda.
//!
//! La ventana es *layered* con transparencia por píxel (Windows solo redondea
//! 8 px las esquinas de una normal), así que no hay `WM_PAINT`: se pinta en un
//! mapa de bits propio y se entrega entero, con su sitio y su tamaño a la vez.
//!
//! Las `unsafe fn` tienen la misma condición que las de `ui`.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};
use windows_numerics::Vector2;

// Medidas en DIP.
/// Aire alrededor de la píldora para la sombra.
pub const MARGIN: f32 = 20.0;
/// Del borde de arriba de la pantalla a la píldora.
pub const GAP: f32 = 10.0;
pub const RADIUS: f32 = 28.0;
/// Las formas en las que descansa el notch, y entre las que se mueve.
///
/// Recogido del todo: por encima del borde, de donde sale y a donde vuelve.
pub const SMALL: Shape = Shape { w: 110.0, h: 22.0, gap: -22.0 };
/// La píldora que se queda con la cuenta atrás (Focus).
pub const FOCUS: Shape = Shape { w: 112.0, h: 36.0, gap: DOCK_GAP };
/// El dock, siempre a la vista: con música (`DOCK`) y sin nada que enseñar.
pub const DOCK: Shape = Shape { w: 176.0, h: 36.0, gap: DOCK_GAP };
pub const DOCK_EMPTY_W: f32 = 96.0;
/// Sin dock, algo que está pasando: un círculo.
pub const ORB: Shape = Shape { w: 36.0, h: 36.0, gap: DOCK_GAP };
/// Un aviso; a su derecha va su círculo.
pub const TOAST: Shape = Shape { w: 316.0, h: 58.0, gap: DOCK_GAP };
const DOCK_GAP: f32 = 8.0;
/// Entre la píldora y los círculos.
const ORB_GAP: f32 = 8.0;
/// Lo que tarda en crecer o recogerse un aviso.
pub const TOAST_MS: f32 = 420.0;
pub const OPEN_MS: f32 = 460.0;
pub const CLOSE_MS: f32 = 280.0;
/// Lo que tarda el alto en ajustarse a los resultados.
pub const GROW_MS: f32 = 140.0;
/// La franja de la onda, bajo la caja.
pub const STRIP_H: f32 = 34.0;
pub const BUTTON_R: f32 = 21.0;
/// Cambiar de pestaña: el resaltado se desliza y la página entra por su lado.
pub const PAGE_MS: f32 = 220.0;
pub const PAGE_SLIDE: f32 = 28.0;

/// Colores de la barra de la voz, de detrás adelante.
const WAVE: [u32; 3] = [0x00ff_2d87, 0x001f_9bea, 0x003f_b4f5];
const POINTS: usize = 72;

/// Tamaño y sitio de la píldora.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Shape {
    pub w: f32,
    pub h: f32,
    /// Del borde de la pantalla a ella.
    pub gap: f32,
}

impl Shape {
    /// Abierto del todo.
    pub fn open(w: f32, h: f32) -> Self {
        Self { w, h, gap: GAP }
    }

    /// A medio camino (`k`, 0-1) hacia `to`.
    pub fn toward(self, to: Self, k: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * k;
        Self { w: mix(self.w, to.w), h: mix(self.h, to.h), gap: mix(self.gap, to.gap) }
    }

    pub fn radius(self) -> f32 {
        RADIUS.min(self.h / 2.0)
    }

    /// Centrada en `cx`.
    pub fn rect(self, cx: f32) -> D2D_RECT_F {
        D2D_RECT_F { left: cx - self.w / 2.0, top: 0.0, right: cx + self.w / 2.0, bottom: self.h }
    }

    /// Los centros de los círculos de la derecha, tan altos como ella. `out`:
    /// cuánto ha salido cada uno (0: detrás de la píldora; 1: en su sitio).
    pub fn orbs(self, cx: f32, out: [f32; ORBS]) -> [f32; ORBS] {
        let mut x = cx + self.w / 2.0;
        out.map(|k| {
            x += (self.h + ORB_GAP) * k;
            x - self.h / 2.0
        })
    }

    /// Lo que ocupan, por cada lado, con todos fuera.
    pub fn side(self) -> f32 {
        (self.h + ORB_GAP) * ORBS as f32
    }
}

/// Los círculos que puede haber, y el orden en que salen.
pub const ORBS: usize = 2;
pub const ORB_FILE: usize = 0;
pub const ORB_CLAUDE: usize = 1;

/// Opacidad de lo de dentro: entra cuando la píldora ya casi está.
pub fn content_alpha(k: f32) -> f32 {
    ((k - 0.45) / 0.5).clamp(0.0, 1.0)
}

/// Sale rápido y frena.
pub fn ease_out(p: f32) -> f32 {
    1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(4)
}

/// Un muelle sin rebote: arranca de parado, coge velocidad y se posa. `ease_out`
/// sale ya lanzado, y en algo que crece tanto como el notch se nota el tirón.
pub fn spring(p: f32) -> f32 {
    const K: f32 = 8.0;
    let at = |p: f32| 1.0 - (1.0 + K * p) * (-K * p).exp();
    at(p.clamp(0.0, 1.0)) / at(1.0)
}

/// Media altura (0-1) de la capa `i` de la barra en `u` (0-1, de punta a
/// punta), con el sonido en `level` (0-1) y `t` segundos de movimiento. Es una
/// barra entera que se afila en las puntas y se hincha con la voz.
pub fn wave(i: usize, u: f32, t: f32, level: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    let n = i as f32;
    let u = u.clamp(0.0, 1.0);
    let taper = (PI * u).sin().max(0.0);
    let level = level.clamp(0.0, 1.0);
    let a = 0.5 + 0.5 * (TAU * 1.6 * u - (2.4 + 0.5 * n) * t + 1.3 * n).sin();
    let b = 0.5 + 0.5 * (TAU * 2.7 * u + (1.7 + 0.4 * n) * t + 2.1 * n).sin();
    let swell = 0.3 + 0.45 * a + 0.25 * b;
    taper.sqrt() * (0.07 + 0.08 * level) + taper * taper * level * swell * 0.85 * [1.0, 0.9, 0.62][i.min(2)]
}

/// Volumen de unas muestras (-1 a 1) como altura de la onda (0-1): en
/// decibelios, de -50 (silencio) a -14 (hablando cerca).
pub fn loudness(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    ((10.0 * mean.max(1e-9).log10() + 50.0) / 36.0).clamp(0.0, 1.0)
}

/// Lo que expresa la cara.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mood {
    Calm,
    /// Escuchando: la boca se abre con la voz.
    Listening,
    /// Pensando: mira arriba.
    Thinking,
    /// No encontró nada.
    Puzzled,
}

/// Mapa de bits propio de la ventana. Solo crece: animar el alto no lo rehace.
pub struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    room: (i32, i32),
}

impl Canvas {
    pub unsafe fn new() -> Self {
        Self { dc: CreateCompatibleDC(None), bmp: HBITMAP::default(), room: (0, 0) }
    }

    /// Prepara `w` × `h` píxeles y los da como destino de `rt`.
    pub unsafe fn bind(&mut self, rt: &ID2D1DCRenderTarget, w: i32, h: i32) -> bool {
        if w <= 0 || h <= 0 {
            return false;
        }
        if w > self.room.0 || h > self.room.1 {
            let (rw, rh) = (w.max(self.room.0), h.max(self.room.1));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: rw,
                    biHeight: -rh,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(self.dc), &raw const bmi, DIB_RGB_COLORS, &raw mut bits, None, 0) else {
                return false;
            };
            SelectObject(self.dc, bmp.into());
            if !self.bmp.is_invalid() {
                let _ = DeleteObject(self.bmp.into());
            }
            self.bmp = bmp;
            self.room = (rw, rh);
        }
        rt.BindDC(self.dc, &RECT { left: 0, top: 0, right: w, bottom: h }).is_ok()
    }

    /// Entrega lo pintado a la ventana, en (x, y) de la pantalla.
    pub unsafe fn present(&self, hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&POINT { x, y }),
            Some(&SIZE { cx: w, cy: h }),
            Some(self.dc),
            Some(&POINT { x: 0, y: 0 }),
            COLORREF(0),
            Some(&raw const blend),
            ULW_ALPHA,
        );
    }

    /// Suelta la memoria (un rato después de cerrar).
    pub unsafe fn free(&mut self) {
        let dc = CreateCompatibleDC(None);
        // Borrar el DC antes suelta el mapa de bits que tenía elegido.
        let _ = DeleteDC(std::mem::replace(&mut self.dc, dc));
        if !self.bmp.is_invalid() {
            let _ = DeleteObject(std::mem::take(&mut self.bmp).into());
        }
        self.room = (0, 0);
    }
}

/// Un pincel con su lienzo, para dibujar las piezas.
pub struct Pen<'a> {
    pub d2d: &'a ID2D1Factory,
    pub rt: &'a ID2D1DCRenderTarget,
    pub brush: &'a ID2D1SolidColorBrush,
    /// Líneas de puntas redondas.
    pub round: &'a ID2D1StrokeStyle,
}

fn v(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

impl Pen<'_> {
    pub unsafe fn ink(&self, hex: u32, a: f32) -> &ID2D1SolidColorBrush {
        self.brush.SetColor(&D2D1_COLOR_F { a, ..super::ui::rgb(hex) });
        self.brush
    }

    /// Sombra suave y borde apenas visible de la píldora `r`; el relleno, negro.
    pub unsafe fn body(&self, r: D2D_RECT_F, rad: f32, color: u32) {
        for i in (1..=7).rev() {
            let d = i as f32 * 2.2;
            let big = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: r.left - d, top: r.top - d + 4.0, right: r.right + d, bottom: r.bottom + d + 4.0 },
                radiusX: rad + d,
                radiusY: rad + d,
            };
            self.rt.FillRoundedRectangle(&raw const big, self.ink(0, 0.045));
        }
        let shape = D2D1_ROUNDED_RECT { rect: r, radiusX: rad, radiusY: rad };
        self.rt.FillRoundedRectangle(&raw const shape, self.ink(color, 1.0));
        self.rt.DrawRoundedRectangle(&raw const shape, self.ink(0x00ff_ffff, 0.09), 1.0, None);
    }

    pub unsafe fn line(&self, a: Vector2, b: Vector2, w: f32, c: u32) {
        self.rt.DrawLine(a, b, self.ink(c, 1.0), w, self.round);
    }

    /// La cara: dos puntos muy separados y una "u" pequeña, con la cabeza
    /// ladeada. Al hablar, la boca se abre con la voz.
    pub unsafe fn face(&self, (cx, cy): (f32, f32), mood: Mood, level: f32, c: u32) {
        // Ladeada unos 20°: `at` pasa de la cara derecha a la pantalla.
        let (sin, cos) = (-0.35_f32).sin_cos();
        let at = |x: f32, y: f32| v(cx + x * cos - y * sin, cy + x * sin + y * cos);
        let up = if mood == Mood::Thinking { -2.5 } else { 0.0 };
        for x in [-10.5, 10.5] {
            let e = D2D1_ELLIPSE { point: at(x, -7.5 + up), radiusX: 2.5, radiusY: 2.5 };
            self.rt.FillEllipse(&raw const e, self.ink(c, 1.0));
        }
        // Media boca y su alto.
        let (half, deep) = match mood {
            Mood::Calm => (3.6, 6.5),
            Mood::Listening => (3.6 + 1.2 * level, 6.5 + 3.5 * level),
            Mood::Thinking => (3.0, 2.5),
            Mood::Puzzled => {
                self.line(at(-4.0, 8.5), at(4.0, 8.5), 2.6, c);
                return;
            }
        };
        // La "u" va recta: solo su sitio se ladea.
        let mouth = at(0.0, 4.5);
        let at = |x: f32, y: f32| v(mouth.X + x, mouth.Y + y);
        let Ok(path) = self.d2d.CreatePathGeometry() else { return };
        let Ok(sink) = path.Open() else { return };
        sink.BeginFigure(at(-half, 0.0), D2D1_FIGURE_BEGIN_HOLLOW);
        // Lados rectos y el fondo redondo.
        let side = (deep - half).max(0.0);
        let low = side + (deep - side) * 4.0 / 3.0;
        sink.AddLine(at(-half, side));
        sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: at(-half, low), point2: at(half, low), point3: at(half, side) });
        sink.AddLine(at(half, 0.0));
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        if sink.Close().is_ok() {
            self.rt.DrawGeometry(&path, self.ink(c, 1.0), 2.6, self.round);
        }
    }

    /// El botón de la derecha: un micro o, grabando, el cuadrado de parar.
    pub unsafe fn button(&self, (cx, cy): (f32, f32), recording: bool, hover: bool, c: u32) {
        let e = D2D1_ELLIPSE { point: v(cx, cy), radiusX: BUTTON_R, radiusY: BUTTON_R };
        self.rt.FillEllipse(&raw const e, self.ink(if hover { 0x003a_3a40 } else { 0x002a_2a2f }, 1.0));
        if recording {
            let q = D2D_RECT_F { left: cx - 6.5, top: cy - 6.5, right: cx + 6.5, bottom: cy + 6.5 };
            let q = D2D1_ROUNDED_RECT { rect: q, radiusX: 2.6, radiusY: 2.6 };
            self.rt.FillRoundedRectangle(&raw const q, self.ink(c, 1.0));
            return;
        }
        let capsule = D2D_RECT_F { left: cx - 3.2, top: cy - 9.0, right: cx + 3.2, bottom: cy + 2.0 };
        let capsule = D2D1_ROUNDED_RECT { rect: capsule, radiusX: 3.2, radiusY: 3.2 };
        self.rt.FillRoundedRectangle(&raw const capsule, self.ink(c, 1.0));
        let Ok(path) = self.d2d.CreatePathGeometry() else { return };
        let Ok(sink) = path.Open() else { return };
        sink.BeginFigure(v(cx - 6.4, cy - 1.0), D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v(cx - 6.4, cy + 7.4), point2: v(cx + 6.4, cy + 7.4), point3: v(cx + 6.4, cy - 1.0) });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        if sink.Close().is_ok() {
            self.rt.DrawGeometry(&path, self.ink(c, 1.0), 1.7, self.round);
        }
        self.line(v(cx, cy + 5.6), v(cx, cy + 9.0), 1.7, c);
    }

    unsafe fn polygon(&self, pts: &[Vector2], c: u32, a: f32) {
        let Ok(path) = self.d2d.CreatePathGeometry() else { return };
        let Ok(sink) = path.Open() else { return };
        sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLines(&pts[1..]);
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        if sink.Close().is_ok() {
            self.rt.FillGeometry(&path, self.ink(c, a), None);
        }
    }

    pub unsafe fn stroke(&self, a: (f32, f32), b: (f32, f32), w: f32, (c, k): (u32, f32)) {
        self.rt.DrawLine(v(a.0, a.1), v(b.0, b.1), self.ink(c, k), w, self.round);
    }

    /// Flecha de abrir: `d` = 1 hacia la derecha, -1 hacia la izquierda.
    pub unsafe fn chevron(&self, (x, y): (f32, f32), r: f32, d: f32, c: u32) {
        self.line(v(x - r * 0.5 * d, y - r), v(x + r * 0.5 * d, y), 1.7, c);
        self.line(v(x + r * 0.5 * d, y), v(x - r * 0.5 * d, y + r), 1.7, c);
    }

    /// Las cuatro esquinas de un marco.
    pub unsafe fn corners(&self, (x, y): (f32, f32), r: f32, c: u32) {
        for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            self.line(v(x + r * sx, y + r * sy), v(x + r * 0.45 * sx, y + r * sy), 1.8, c);
            self.line(v(x + r * sx, y + r * sy), v(x + r * sx, y + r * 0.45 * sy), 1.8, c);
        }
    }

    pub unsafe fn cross(&self, (x, y): (f32, f32), r: f32, c: u32, a: f32) {
        self.stroke((x - r, y - r), (x + r, y + r), 1.5, (c, a));
        self.stroke((x - r, y + r), (x + r, y - r), 1.5, (c, a));
    }

    /// Dos corcheas.
    pub unsafe fn note(&self, (x, y): (f32, f32), k: f32, c: u32) {
        for dx in [-4.6, 4.6] {
            let e = D2D1_ELLIPSE { point: v(x + dx * k, y + 5.0 * k), radiusX: 2.7 * k, radiusY: 2.2 * k };
            self.rt.FillEllipse(&raw const e, self.ink(c, 1.0));
        }
        self.line(v(x - 2.5 * k, y + 5.0 * k), v(x - 2.5 * k, y - 5.0 * k), 1.6 * k, c);
        self.line(v(x + 6.7 * k, y + 5.0 * k), v(x + 6.7 * k, y - 6.6 * k), 1.6 * k, c);
        self.line(v(x - 2.5 * k, y - 5.0 * k), v(x + 6.7 * k, y - 6.6 * k), 2.4 * k, c);
    }

    pub unsafe fn play(&self, (x, y): (f32, f32), k: f32, playing: bool, c: u32, a: f32) {
        if playing {
            for dx in [-4.3, 4.3] {
                let r = D2D_RECT_F { left: x + (dx - 2.1) * k, top: y - 7.0 * k, right: x + (dx + 2.1) * k, bottom: y + 7.0 * k };
                let r = D2D1_ROUNDED_RECT { rect: r, radiusX: 1.4 * k, radiusY: 1.4 * k };
                self.rt.FillRoundedRectangle(&raw const r, self.ink(c, a));
            }
        } else {
            self.polygon(&[v(x - 4.8 * k, y - 7.0 * k), v(x + 7.0 * k, y), v(x - 4.8 * k, y + 7.0 * k)], c, a);
        }
    }

    /// Siguiente (`d` = 1) o anterior (-1): dos triángulos.
    pub unsafe fn skip(&self, (x, y): (f32, f32), d: f32, c: u32, a: f32) {
        for dx in [-9.5, 0.0] {
            let x = x + dx * d;
            self.polygon(&[v(x, y - 6.0), v(x + 9.8 * d, y), v(x, y + 6.0)], c, a);
        }
    }

    pub unsafe fn shuffle(&self, (x, y): (f32, f32), c: u32, a: f32) {
        for s in [-1.0, 1.0] {
            let y = |d: f32| y + d * s;
            self.stroke((x - 8.0, y(4.2)), (x - 4.0, y(4.2)), 1.5, (c, a));
            self.stroke((x - 4.0, y(4.2)), (x + 3.0, y(-4.2)), 1.5, (c, a));
            self.stroke((x + 3.0, y(-4.2)), (x + 8.0, y(-4.2)), 1.5, (c, a));
            self.stroke((x + 5.4, y(-6.6)), (x + 8.0, y(-4.2)), 1.5, (c, a));
            self.stroke((x + 5.4, y(-1.8)), (x + 8.0, y(-4.2)), 1.5, (c, a));
        }
    }

    pub unsafe fn speaker(&self, (x, y): (f32, f32), muted: bool, c: u32, a: f32) {
        let body = [(-9.0, -2.8), (-5.8, -2.8), (-1.2, -6.8), (-1.2, 6.8), (-5.8, 2.8), (-9.0, 2.8)];
        self.polygon(&body.map(|(dx, dy)| v(x + dx, y + dy)), c, a);
        if muted {
            self.cross((x + 5.8, y), 3.0, c, a);
            return;
        }
        for (r, dx) in [(3.0, 2.0), (6.0, 4.2)] {
            let Ok(path) = self.d2d.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(v(x + dx, y - r), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: v(x + dx + r, y), point2: v(x + dx, y + r) });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_ok() {
                self.rt.DrawGeometry(&path, self.ink(c, a), 1.6, self.round);
            }
        }
    }

    /// El destello de Claude: rayos desiguales desde el centro.
    pub unsafe fn spark(&self, (x, y): (f32, f32), r: f32, c: u32, a: f32) {
        const RAYS: [f32; 11] = [1.0, 0.84, 0.96, 0.8, 1.0, 0.88, 0.94, 0.82, 1.0, 0.86, 0.92];
        // Pequeño, con todos sería una mancha.
        let n = if r < 8.0 { 8 } else { RAYS.len() };
        for (i, len) in RAYS.into_iter().take(n).enumerate() {
            let (sin, cos) = (std::f32::consts::TAU * i as f32 / n as f32 - 1.4).sin_cos();
            self.stroke((x, y), (x + r * len * cos, y + r * len * sin), r * 0.21, (c, a));
        }
    }

    pub unsafe fn dot(&self, (x, y): (f32, f32), r: f32, c: u32, a: f32) {
        let e = D2D1_ELLIPSE { point: v(x, y), radiusX: r, radiusY: r };
        self.rt.FillEllipse(&raw const e, self.ink(c, a));
    }

    /// Un anillo; con `part` < 1, solo ese trozo desde `from` (en vueltas, 0
    /// arriba), sobre su pista.
    pub unsafe fn ring(&self, (x, y): (f32, f32), r: f32, w: f32, (from, part): (f32, f32), (c, a): (u32, f32)) {
        let e = D2D1_ELLIPSE { point: v(x, y), radiusX: r, radiusY: r };
        if part >= 1.0 {
            self.rt.DrawEllipse(&raw const e, self.ink(c, a), w, None);
            return;
        }
        self.rt.DrawEllipse(&raw const e, self.ink(0x00ff_ffff, 0.2 * a), w, None);
        let Ok(path) = self.d2d.CreatePathGeometry() else { return };
        let Ok(sink) = path.Open() else { return };
        let at = |turn: f32| {
            let (sin, cos) = (std::f32::consts::TAU * turn).sin_cos();
            v(x + r * sin, y - r * cos)
        };
        sink.BeginFigure(at(from), D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: at(from + part),
            size: D2D_SIZE_F { width: r, height: r },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if part > 0.5 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        if sink.Close().is_ok() {
            self.rt.DrawGeometry(&path, self.ink(c, a), w, self.round);
        }
    }

    /// Un visto o, si falta algo del usuario, una exclamación.
    pub unsafe fn verdict(&self, (x, y): (f32, f32), k: f32, asks: bool, c: u32, a: f32) {
        let at = |dx: f32, dy: f32| (x + dx * k, y + dy * k);
        if asks {
            self.stroke(at(0.0, -4.2), at(0.0, 0.8), 1.7 * k, (c, a));
            self.dot(at(0.0, 4.2), 1.1 * k, c, a);
        } else {
            self.stroke(at(-3.6, 0.2), at(-1.0, 2.8), 1.6 * k, (c, a));
            self.stroke(at(-1.0, 2.8), at(3.8, -2.6), 1.6 * k, (c, a));
        }
    }

    /// La flecha de una descarga.
    pub unsafe fn down(&self, (x, y): (f32, f32), k: f32, c: u32, a: f32) {
        let w = 2.0 * k;
        self.stroke((x, y - 4.6 * k), (x, y + 4.4 * k), w, (c, a));
        self.stroke((x - 3.8 * k, y + 0.8 * k), (x, y + 4.6 * k), w, (c, a));
        self.stroke((x + 3.8 * k, y + 0.8 * k), (x, y + 4.6 * k), w, (c, a));
    }

    pub unsafe fn stopwatch(&self, (x, y): (f32, f32), c: u32) {
        let e = D2D1_ELLIPSE { point: v(x, y + 1.0), radiusX: 6.8, radiusY: 6.8 };
        self.rt.DrawEllipse(&raw const e, self.ink(c, 1.0), 1.6, None);
        self.line(v(x, y + 1.0), v(x, y - 2.6), 1.6, c);
        self.line(v(x - 2.4, y - 8.4), v(x + 2.4, y - 8.4), 1.6, c);
    }

    /// La onda de `x0` a `x1`, centrada en `cy` y con media altura `h`.
    pub unsafe fn waves(&self, (x0, x1): (f32, f32), cy: f32, h: f32, t: f32, level: f32) {
        for (i, color) in WAVE.into_iter().enumerate() {
            let at = |k: usize| k as f32 / POINTS as f32;
            let y = |u: f32| h * wave(i, u, t, level);
            let up = (0..=POINTS).map(|k| v(x0 + (x1 - x0) * at(k), cy - y(at(k))));
            let down = (0..=POINTS).rev().map(|k| v(x0 + (x1 - x0) * at(k), cy + y(at(k))));
            let pts: Vec<Vector2> = up.chain(down).collect();
            let Ok(path) = self.d2d.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLines(&pts[1..]);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_ok() {
                self.rt.FillGeometry(&path, self.ink(color, 0.9), None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pill_grows_from_small_to_full() {
        let full = Shape::open(680.0, 110.0);
        for from in [SMALL, FOCUS, DOCK, ORB, TOAST] {
            assert_eq!(from.toward(full, 0.0), from);
            assert_eq!(from.toward(full, 1.0), full);
            let steps: Vec<_> = (0..=20).map(|i| from.toward(full, spring(i as f32 / 20.0))).collect();
            assert!(steps.windows(2).all(|p| p[1].w >= p[0].w && p[1].h >= p[0].h && p[1].w <= 680.0));
        }
        // Recogida del todo no asoma.
        const { assert!(SMALL.gap + SMALL.h <= 0.0) };
        assert!(content_alpha(0.3) <= 0.0 && content_alpha(1.0) >= 1.0);
    }

    #[test]
    fn the_spring_starts_still_and_settles() {
        assert!(spring(0.0).abs() < 1e-6 && (spring(1.0) - 1.0).abs() < 1e-6);
        // Sin tirón al salir ni frenazo al llegar.
        assert!(spring(0.01) < 0.01 && 1.0 - spring(0.95) < 0.002);
        assert!((1..=100).all(|i| spring(i as f32 / 100.0) >= spring((i - 1) as f32 / 100.0)));
    }

    /// Los círculos salen de detrás de la píldora, sin pisarse ni salirse de
    /// la ventana.
    #[test]
    fn orbs_come_out_from_behind_the_pill() {
        for s in [DOCK, FOCUS, TOAST] {
            let r = s.rect(200.0);
            assert!(s.orbs(200.0, [0.0; ORBS]).iter().all(|x| x + s.h / 2.0 <= r.right + 1e-3));
            let [a, b] = s.orbs(200.0, [1.0; ORBS]);
            assert!(a - s.h / 2.0 >= r.right + ORB_GAP - 1e-3 && b - a >= s.h + ORB_GAP - 1e-3);
            assert!(b + s.h / 2.0 <= r.right + s.side() + 1e-3);
            // Sin el primero, el segundo ocupa su sitio.
            assert!((s.orbs(200.0, [0.0, 1.0])[1] - a).abs() < 1e-3);
        }
    }

    #[test]
    fn the_wave_dies_at_the_ends_and_follows_the_voice() {
        for i in 0..3 {
            for s in 0..200 {
                let t = s as f32 * 0.05;
                assert!(wave(i, 0.0, t, 1.0) < 1e-3 && wave(i, 1.0, t, 1.0) < 1e-3);
                // Una barra entera: nunca se corta por el medio.
                assert!((1..20).all(|k| wave(i, k as f32 / 20.0, t, 0.5) > 0.03));
                let (quiet, loud) = (wave(i, 0.5, t, 0.0), wave(i, 0.5, t, 1.0));
                assert!((0.0..=1.0).contains(&loud) && quiet <= loud);
            }
        }
    }

    #[test]
    fn loudness_goes_from_silence_to_voice() {
        assert!(loudness(&[]) <= 0.0 && loudness(&[0.0; 100]) <= 0.0);
        assert!(loudness(&[0.02; 100]) > 0.2 && loudness(&[0.02; 100]) < 0.7);
        assert!(loudness(&[0.5; 100]) >= 1.0);
    }
}
