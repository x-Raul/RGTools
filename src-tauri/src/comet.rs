//! Cometa del estilo "Dynamic": el punto de la línea de tiempo es la cabeza y
//! detrás lleva tres cintas de seda trenzadas (graves, medios y agudos), con
//! los colores de la carátula.
//!
//! El sonido entra por el punto y viaja hacia atrás: lo que se ve en la estela
//! es lo que acaba de sonar. En cada golpe de graves el punto late y suelta
//! unas chispas. Lo pintan igual (`draw`) el widget y el mezclador.

use crate::audio::BANDS;
use std::f32::consts::TAU;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Factory, ID2D1LinearGradientBrush, ID2D1PathGeometry, ID2D1RenderTarget, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
};
use windows_numerics::Vector2;

/// Una cinta: sus bandas del audio y la onda que la recorre.
struct Ribbon {
    bands: (usize, usize),
    /// Alto relativo (0-1).
    height: f32,
    /// De cresta a cresta, en DIP.
    length: f32,
    /// Lo que corre la onda hacia atrás, en DIP por segundo.
    speed: f32,
}

/// De detrás adelante.
const RIBBONS: [Ribbon; 3] = [
    Ribbon { bands: (0, 4), height: 1.0, length: 68.0, speed: 62.0 },
    Ribbon { bands: (4, 9), height: 0.88, length: 45.0, speed: 74.0 },
    Ribbon { bands: (9, BANDS), height: 0.68, length: 29.0, speed: 80.0 },
];
const COUNT: usize = RIBBONS.len();

/// Lo que tarda el sonido en recorrer la estela, en DIP por segundo.
const FLOW: f32 = 70.0;
/// La memoria de lo que ha sonado: una muestra cada `STEP` segundos.
const STEP: f32 = 1.0 / 60.0;
const MEMORY: usize = 300;

const SPARKS: usize = 24;
/// Frenado de las chispas (s): recorren como mucho velocidad × `DRAG`.
const DRAG: f32 = 0.35;

#[derive(Clone, Copy, Default)]
struct Spark {
    /// Segundos de vida que lleva y los que dura (0 = apagada).
    age: f32,
    life: f32,
    /// Velocidad inicial, desde el punto (DIP por segundo).
    v: (f32, f32),
    r: f32,
    tone: usize,
}

pub struct Comet {
    /// Nivel suavizado de cada cinta, ahora.
    level: [f32; COUNT],
    /// Los de antes, en anillo; `head` es el último.
    past: Box<[[f32; COUNT]; MEMORY]>,
    head: usize,
    /// Tiempo desde la última muestra (menos de `STEP`).
    since: f32,
    phase: [f32; COUNT],
    twist: f32,
    /// Media lenta de los graves: un golpe es lo que la supera de repente.
    calm: f32,
    /// Desde el último golpe (s).
    rested: f32,
    beat: f32,
    sparks: [Spark; SPARKS],
    next: usize,
    rng: u32,
}

impl Default for Comet {
    fn default() -> Self {
        let mut c = Self {
            level: [0.0; COUNT],
            past: Box::new([[0.0; COUNT]; MEMORY]),
            head: 0,
            since: 0.0,
            phase: [0.0; COUNT],
            twist: 0.0,
            calm: 0.0,
            rested: 1.0,
            beat: 0.0,
            sparks: [Spark::default(); SPARKS],
            next: 0,
            rng: 1,
        };
        c.song("");
        c
    }
}

impl Comet {
    /// Cada canción, su trenza: las fases salen del título (las mismas en el
    /// widget y en el mezclador).
    pub fn song(&mut self, title: &str) {
        self.rng = title.bytes().fold(0x2545_f491u32, |h, c| h.rotate_left(5) ^ u32::from(c)).max(1);
        for i in 0..COUNT {
            self.phase[i] = TAU * self.random();
        }
        self.twist = TAU * self.random();
    }

    /// 0-1 (xorshift: basta para esto).
    fn random(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        (self.rng >> 8) as f32 / (1u32 << 24) as f32
    }

    /// Avanza `dt` segundos. En pausa la estela se queda quieta.
    pub fn step(&mut self, dt: f32, bands: &[f32; BANDS], playing: bool) {
        self.beat *= (-dt / 0.16).exp();
        for s in &mut self.sparks {
            s.age += dt;
        }
        if !playing {
            return;
        }
        for (i, r) in RIBBONS.iter().enumerate() {
            let heard = bands[r.bands.0..r.bands.1].iter().copied().fold(0.0, f32::max).clamp(0.0, 1.0);
            let tau = if heard > self.level[i] { 0.05 } else { 0.2 };
            self.level[i] += (heard - self.level[i]) * (1.0 - (-dt / tau).exp());
            self.phase[i] = (self.phase[i] + TAU * r.speed / r.length * dt) % TAU;
        }
        self.twist = (self.twist + 0.7 * dt) % TAU;
        self.since += dt;
        while self.since >= STEP {
            self.since -= STEP;
            self.head = (self.head + 1) % MEMORY;
            self.past[self.head] = self.level;
        }
        let bass = bands[..4].iter().copied().fold(0.0, f32::max).clamp(0.0, 1.0);
        self.rested += dt;
        if bass > self.calm + 0.14 && self.rested > 0.2 {
            self.rested = 0.0;
            self.beat = 1.0;
            self.burst();
        }
        self.calm += (bass - self.calm) * (1.0 - (-dt / 0.3).exp());
    }

    fn burst(&mut self) {
        for i in 0..5 {
            let side = if i % 2 == 0 { 1.0 } else { -1.0 };
            self.sparks[self.next] = Spark {
                age: 0.0,
                life: 0.6 + 0.6 * self.random(),
                v: (-30.0 - 75.0 * self.random(), side * (12.0 + 18.0 * self.random())),
                r: 0.8 + 0.6 * self.random(),
                tone: i % COUNT,
            };
            self.next = (self.next + 1) % SPARKS;
        }
    }

    /// Latido del punto (0-1): 1 en el golpe y se va enseguida.
    pub fn beat(&self) -> f32 {
        self.beat
    }

    /// Nivel de la cinta `i` cuando pasó por el punto lo que ahora está a `d`
    /// DIP de él.
    fn heard(&self, i: usize, d: f32) -> f32 {
        let ago = (d / FLOW - self.since) / STEP;
        if ago <= 0.0 {
            let k = (d / FLOW / self.since.max(1e-6)).clamp(0.0, 1.0);
            return self.level[i] + (self.past[self.head][i] - self.level[i]) * k;
        }
        let ago = ago.min((MEMORY - 2) as f32);
        let n = ago as usize;
        let at = |n: usize| self.past[(self.head + MEMORY - n) % MEMORY][i];
        at(n) + (at(n + 1) - at(n)) * (ago - n as f32)
    }

    /// Los dos bordes de la cinta `i` (-1 a 1 respecto a la línea) a `d` DIP
    /// por detrás del punto, con `span` DIP escuchados.
    fn edges(&self, i: usize, d: f32, span: f32) -> (f32, f32) {
        let r = &RIBBONS[i];
        let a = r.height * envelope(d, span) * (0.22 + 0.78 * self.heard(i, d).powf(0.7));
        let x = TAU * d / r.length - self.phase[i];
        // El segundo borde va desfasado, unas veces más y otras menos: la
        // cinta se ensancha, se cruza y se da la vuelta.
        let turn = 0.95 + 0.75 * (TAU * d / 130.0 - self.twist + i as f32 * 2.1).sin();
        (a * x.sin(), a * 0.78 * (x + turn).sin())
    }

    /// Estela y chispas de `x0` al punto (`xt`), alrededor de `y`. `s`: píxeles
    /// por DIP; `reach`: lo más que se aparta de la línea, en píxeles; `pal`:
    /// el color principal y los demás de la carátula; `dark`: fondo oscuro.
    pub unsafe fn draw(
        &self,
        d2d: &ID2D1Factory,
        rt: &ID2D1RenderTarget,
        (x0, xt, y): (f32, f32, f32),
        (s, reach, amp): (f32, f32, f32),
        pal: &[D2D1_COLOR_F],
        dark: bool,
    ) {
        let Some(&main) = pal.first() else { return };
        let length = xt - x0;
        if length < 1.0 {
            return;
        }
        let across = (x0, xt);
        // El hilo del que tira el punto: siempre se ve cuánto se ha oído.
        if let Some(b) = gradient(rt, across, [fade(main, 0.5), fade(main, 0.85), main]) {
            rt.DrawLine(Vector2 { X: x0, Y: y }, Vector2 { X: xt, Y: y }, &b, 2.0 * s, None);
        }
        let span = length / s;
        if amp < 0.01 || span < 12.0 {
            return;
        }
        // Hacia la cabeza se encienden; en una barra clara, sin blanquear.
        let heat = if dark { 0.35 } else { 0.0 };
        let tone = |i: usize| pal[[0, 1, pal.len() - 1][i % COUNT] % pal.len()];
        let n = span.ceil() as usize;
        for i in 0..COUNT {
            let (mut top, mut low) = (Vec::with_capacity(2 * n + 2), Vec::with_capacity(n + 1));
            for k in 0..=n {
                let x = length * k as f32 / n as f32;
                let (a, b) = self.edges(i, (length - x) / s, span);
                top.push(Vector2 { X: x0 + x, Y: y - a * reach * amp });
                low.push(Vector2 { X: x0 + x, Y: y - b * reach * amp });
            }
            let c = tone(i);
            let hot = toward_white(c, heat);
            let line = gradient(rt, across, [fade(c, 0.25), fade(c, 0.8), hot]);
            let edge = path(d2d, &top, false);
            let silk = gradient(rt, across, [fade(c, 0.1), fade(c, 0.4), fade(hot, 0.7)]);
            top.extend(low.into_iter().rev());
            if let (Some(g), Some(b)) = (path(d2d, &top, true), silk) {
                rt.FillGeometry(&g, &b, None);
            }
            if let (Some(g), Some(b)) = (edge, line) {
                rt.DrawGeometry(&g, &b, 1.1 * s, None);
            }
        }
        for p in self.sparks.iter().filter(|p| p.age < p.life) {
            let run = DRAG * (1.0 - (-p.age / DRAG).exp()) * s;
            // Mientras arden, la estela también se las lleva hacia atrás.
            let x = xt + p.v.0 * run - 12.0 * p.age * s;
            let dy = (p.v.1 * run).clamp(-reach, reach);
            if x < x0 {
                continue;
            }
            let left = 1.0 - p.age / p.life;
            let c = fade(toward_white(tone(p.tone), heat * 1.2), left * amp);
            if let Ok(b) = rt.CreateSolidColorBrush(&raw const c, None) {
                let r = p.r * s * (0.5 + 0.5 * left);
                let dot = D2D1_ELLIPSE { point: Vector2 { X: x, Y: y - dy }, radiusX: r, radiusY: r };
                rt.FillEllipse(&raw const dot, &b);
            }
        }
    }
}

/// Cuánto se abre la estela a `d` DIP del punto: nace en él, se abre
/// enseguida y se va calmando hasta quedar en nada al principio de la línea.
fn envelope(d: f32, span: f32) -> f32 {
    let smooth = |k: f32| {
        let k = k.clamp(0.0, 1.0);
        k * k * (3.0 - 2.0 * k)
    };
    let end = (span * 0.45).clamp(1.0, 70.0);
    smooth(d / 15.0) * smooth((span - d) / end) * (0.5 + 0.5 * (-d / 120.0).exp())
}

/// Compañeros de un color para las cintas, si no los da la carátula: los
/// tonos de al lado, el color principal el primero.
pub fn kin(main: D2D1_COLOR_F) -> Vec<D2D1_COLOR_F> {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    let hex = byte(main.r) << 16 | byte(main.g) << 8 | byte(main.b);
    let part = |c: u32, at: u32| ((c >> at) & 0xff) as f32 / 255.0;
    let near = |deg| {
        let c = crate::art::shift_hue(hex, deg);
        D2D1_COLOR_F { r: part(c, 16), g: part(c, 8), b: part(c, 0), a: main.a }
    };
    vec![main, near(20.0), near(-38.0)]
}

fn fade(c: D2D1_COLOR_F, k: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a: c.a * k, ..c }
}

fn toward_white(c: D2D1_COLOR_F, k: f32) -> D2D1_COLOR_F {
    let m = |v: f32| v + (1.0 - v) * k;
    D2D1_COLOR_F { r: m(c.r), g: m(c.g), b: m(c.b), a: c.a }
}

/// Degradado horizontal: principio, a dos tercios y en el punto.
unsafe fn gradient(rt: &ID2D1RenderTarget, (l, r): (f32, f32), c: [D2D1_COLOR_F; 3]) -> Option<ID2D1LinearGradientBrush> {
    let stops = [
        D2D1_GRADIENT_STOP { position: 0.0, color: c[0] },
        D2D1_GRADIENT_STOP { position: 0.65, color: c[1] },
        D2D1_GRADIENT_STOP { position: 1.0, color: c[2] },
    ];
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: Vector2 { X: l, Y: 0.0 },
        endPoint: Vector2 { X: r, Y: 0.0 },
    };
    let coll = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
    rt.CreateLinearGradientBrush(&raw const props, None, &coll).ok()
}

unsafe fn path(d2d: &ID2D1Factory, pts: &[Vector2], filled: bool) -> Option<ID2D1PathGeometry> {
    let (first, rest) = pts.split_first()?;
    let (begin, end): (D2D1_FIGURE_BEGIN, _) = if filled {
        (D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED)
    } else {
        (D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN)
    };
    let geo = d2d.CreatePathGeometry().ok()?;
    let sink = geo.Open().ok()?;
    sink.BeginFigure(*first, begin);
    sink.AddLines(rest);
    sink.EndFigure(end);
    sink.Close().ok()?;
    Some(geo)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn played(title: &str, seconds: f32, bands: [f32; BANDS]) -> Comet {
        let mut c = Comet::default();
        c.song(title);
        for _ in 0..(seconds * 60.0) as usize {
            c.step(1.0 / 60.0, &bands, true);
        }
        c
    }

    #[test]
    fn tail_is_born_at_the_dot_and_dies_at_the_start() {
        assert!(envelope(0.0, 200.0).abs() < 1e-6 && envelope(200.0, 200.0).abs() < 1e-6);
        assert!(envelope(25.0, 200.0) > envelope(120.0, 200.0));
    }

    #[test]
    fn same_song_and_sound_give_the_same_tail() {
        // Lo que garantiza el mismo dibujo en el widget y en el mezclador.
        let run = |t| (0..COUNT).map(|i| played(t, 1.5, [0.7; BANDS]).edges(i, 40.0, 150.0)).collect::<Vec<_>>();
        assert_eq!(run("Song"), run("Song"));
        assert_ne!(run("Song"), run("Other"));
    }

    #[test]
    fn stays_within_reach() {
        let mut c = Comet::default();
        for _ in 0..600 {
            c.step(1.0 / 60.0, &[1.0; BANDS], true);
            for i in 0..COUNT {
                for d in 0..=30 {
                    let (a, b) = c.edges(i, d as f32 * 10.0, 300.0);
                    assert!(a.abs() <= 1.0 && b.abs() <= 1.0);
                }
            }
        }
    }

    #[test]
    fn sound_travels_back_from_the_dot() {
        let mut c = played("", 5.0, [0.0; BANDS]);
        for _ in 0..30 {
            c.step(1.0 / 60.0, &[1.0; BANDS], true);
        }
        // Medio segundo sonando: ha llegado a 35 DIP y no más allá.
        assert!(c.heard(0, 10.0) > 0.9);
        assert!(c.heard(0, 45.0) < 0.05);
    }

    /// La estela corre sin saltos aunque los fotogramas no vayan a compás.
    #[test]
    fn flows_smoothly_with_uneven_frames() {
        let mut c = Comet::default();
        let mut last = c.heard(0, 30.0);
        let mut t = 0.0f32;
        for n in 0..2000 {
            let dt = [0.004, 0.016, 0.009, 0.021][n % 4];
            t += dt;
            c.step(dt, &[0.5 + 0.5 * (t * 6.0).sin(); BANDS], true);
            let h = c.heard(0, 30.0);
            // El primer segundo es el arranque desde el silencio.
            assert!(n < 80 || (h - last).abs() < 0.12, "{last} -> {h}");
            last = h;
        }
    }

    #[test]
    fn beats_on_a_hit_but_not_on_a_steady_sound() {
        let mut c = played("", 3.0, [0.6; BANDS]);
        assert!(c.beat() < 0.01);
        c.step(1.0 / 60.0, &[1.0; BANDS], true);
        assert!(c.beat() > 0.9 && c.sparks.iter().any(|s| s.age < s.life));
    }

    #[test]
    fn stops_in_pause() {
        let mut c = played("", 1.0, [1.0; BANDS]);
        let was = c.edges(1, 40.0, 150.0);
        c.step(0.1, &[1.0; BANDS], false);
        assert_eq!(was, c.edges(1, 40.0, 150.0));
    }
}
