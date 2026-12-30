//! La página Calendar del notch: el mes, la agenda y eventos propios, que se
//! escriben tal cual ("Coffee with Ana 1pm") sobre el día elegido. Todo queda
//! en este PC; no se conecta a ninguna cuenta.
//!
//! Los días son números: cuántos van desde el 1 de enero de 1970.

use serde_json::{json, Value};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows_numerics::Vector2;

use super::nook::{text, Fmts};
use super::notch::Pen;

pub const H: f32 = 304.0;
const LEFT: (f32, f32) = (26.0, 318.0);
const GRID: (f32, f32) = (346.0, 654.0);
const LIST: (f32, f32) = (48.0, 262.0);
const GRID_Y: f32 = 70.0;
const CELL_H: f32 = 35.5;
const CELL_W: f32 = (GRID.1 - GRID.0) / 7.0;
const DAY_H: f32 = 24.0;
const EVENT_H: f32 = 50.0;
const HI: u32 = 0x00f2_f2f5;
const LO: u32 = 0x008a_8a94;
const RED: u32 = 0x00ff_453a;
const COLORS: [u32; 4] = [0x00b4_8cff, 0x005a_a9ff, 0x00ff_a84a, 0x005f_d39a];
const MONTHS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

// -- Fechas ---------------------------------------------------------------------

/// Año, mes (1-12) y día → número de día (calendario gregoriano).
pub fn day_of(y: i32, m: i32, d: i32) -> i32 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub fn civil(day: i32) -> (i32, i32, i32) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i32::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

/// 0, domingo.
pub fn weekday(day: i32) -> i32 {
    (day + 4).rem_euclid(7)
}

/// Semana ISO: la del jueves.
fn week(day: i32) -> i32 {
    let thu = day - (weekday(day) + 6) % 7 + 3;
    (thu - day_of(civil(thu).0, 1, 1)) / 7 + 1
}

fn name(day: i32) -> &'static str {
    DAYS[weekday(day) as usize]
}

pub fn today() -> i32 {
    // SAFETY: sin argumentos; devuelve la hora por valor.
    let t = unsafe { GetLocalTime() };
    day_of(i32::from(t.wYear), i32::from(t.wMonth), i32::from(t.wDay))
}

// -- Eventos --------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Event {
    pub day: i32,
    /// Minutos desde medianoche; `None`, todo el día.
    pub start: Option<u16>,
    pub end: Option<u16>,
    pub text: String,
    /// De Google: ni se guarda ni se borra desde aquí.
    pub remote: bool,
}

pub fn to_json(events: &[Event]) -> Value {
    let one = |e: &Event| {
        let (y, m, d) = civil(e.day);
        json!({ "date": format!("{y:04}-{m:02}-{d:02}"), "start": e.start, "end": e.end, "text": e.text })
    };
    events.iter().filter(|e| !e.remote).map(one).collect()
}

pub fn from_json(v: &Value) -> Vec<Event> {
    let one = |v: &Value| {
        let mut p = v["date"].as_str()?.splitn(3, '-').map(str::parse::<i32>);
        let (y, m, d) = (p.next()?.ok()?, p.next()?.ok()?, p.next()?.ok()?);
        let day = (1..=9999).contains(&y).then(|| day_of(y, m, d)).filter(|n| civil(*n) == (y, m, d))?;
        let min = |k: &str| v[k].as_u64().and_then(|n| u16::try_from(n).ok()).filter(|n| *n < 1440);
        Some(Event { day, start: min("start"), end: min("end"), text: v["text"].as_str()?.to_string(), remote: false })
    };
    let mut out: Vec<Event> = v.as_array().map_or_default(|a| a.iter().filter_map(one).collect());
    sort(&mut out);
    out
}

/// Cambia los de Google por los recién leídos.
pub fn replace_remote(events: &mut Vec<Event>, new: Vec<Event>) {
    events.retain(|e| !e.remote);
    events.extend(new);
    sort(events);
}

fn sort(events: &mut [Event]) {
    events.sort_by_key(|e| (e.day, e.start));
}

/// "1pm", "1:30pm", "13:00" → minutos, y si decía am o pm. `loose` admite un
/// número a secas ("5"), que de 1 a 7 es de la tarde.
fn time(s: &str, loose: bool) -> Option<(u16, bool)> {
    let s = s.to_lowercase();
    let (n, half) = match (s.strip_suffix("am"), s.strip_suffix("pm")) {
        (Some(n), _) => (n, Some(0)),
        (_, Some(n)) => (n, Some(12)),
        _ => (s.as_str(), None),
    };
    let (h, m) = n.split_once(':').unwrap_or((n, ""));
    if h.is_empty() || h.len() > 2 || (m.is_empty() && half.is_none() && !loose) || !(m.is_empty() || m.len() == 2) {
        return None;
    }
    let (h, m) = (h.parse::<u16>().ok()?, if m.is_empty() { 0 } else { m.parse::<u16>().ok()? });
    let h = match half {
        Some(add) if (1..=12).contains(&h) => h % 12 + add,
        Some(_) => return None,
        None if !n.contains(':') && (1..=7).contains(&h) => h + 12,
        None => h,
    };
    (h < 24 && m < 60).then_some((h * 60 + m, half.is_some()))
}

/// Lo escrito → texto, inicio y fin.
fn parse(s: &str) -> (String, Option<u16>, Option<u16>) {
    let mut words: Vec<String> = s.split_whitespace().map(String::from).collect();
    // "1 pm" → "1pm".
    for i in (1..words.len()).rev() {
        if matches!(words[i].to_lowercase().as_str(), "am" | "pm") && words[i - 1].ends_with(|c: char| c.is_ascii_digit()) {
            let half = words.remove(i);
            words[i - 1].push_str(&half);
        }
    }
    let before = |i: usize| i > 0 && matches!(words[i - 1].to_lowercase().as_str(), "at" | "las" | "la" | "@");
    let found = (0..words.len()).find_map(|i| {
        let w = words[i].trim_end_matches([',', '.']);
        if let Some((a, b)) = w.split_once(['-', '–']) {
            // "11-11:30am": la mitad del día la dice el final.
            let (end, said) = time(b, false)?;
            let tail = if said && !a.ends_with(['m', 'M']) { &b[b.len() - 2..] } else { "" };
            let start = time(&format!("{a}{tail}"), false)?.0;
            let start = if start > end && start >= 720 { start - 720 } else { start };
            return Some((i, start, Some(end).filter(|e| *e > start)));
        }
        time(w, before(i)).map(|(t, _)| (i, t, None))
    });
    let Some((i, start, end)) = found else { return (words.join(" "), None, None) };
    let mut from = i;
    while from > 0 && matches!(words[from - 1].to_lowercase().as_str(), "at" | "a" | "las" | "la" | "@") {
        from -= 1;
    }
    words.drain(from..=i);
    (words.join(" "), Some(start), end)
}

/// 810 → "1:30 PM".
fn hour(m: u16) -> String {
    let h = m / 60;
    format!("{}:{:02} {}", if h.is_multiple_of(12) { 12 } else { h % 12 }, m % 60, if h < 12 { "AM" } else { "PM" })
}

// -- La página --------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Day(i32),
    /// Meses adelante o atrás.
    Month(i32),
    /// El evento; con `true`, su botón de borrar.
    Event(usize, bool),
}

enum Row {
    Day(i32),
    /// El día elegido no tiene nada.
    Nothing,
    Event(usize),
}

pub struct Cal {
    today: i32,
    /// Día elegido: los eventos nuevos van aquí y la agenda empieza en él.
    sel: i32,
    /// Año y mes a la vista.
    month: (i32, i32),
    skip: usize,
}

const ARROWS: [(f32, i32); 2] = [(GRID.1 - 46.0, -1), (GRID.1 - 13.0, 1)];
const ARROW_Y: f32 = 31.0;

fn r(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

impl Cal {
    pub fn new() -> Self {
        let mut c = Self { today: 0, sel: 0, month: (1970, 1), skip: 0 };
        c.open();
        c
    }

    /// Al abrir la página, a hoy.
    pub fn open(&mut self) {
        self.today = today();
        self.select(self.today);
    }

    fn select(&mut self, day: i32) {
        self.sel = day;
        let (y, m, _) = civil(day);
        self.month = (y, m);
        self.skip = 0;
    }

    pub fn walk(&mut self, days: i32) {
        self.select(self.sel + days);
    }

    fn turn(&mut self, by: i32) {
        let n = self.month.0 * 12 + self.month.1 - 1 + by;
        self.month = (n.div_euclid(12), n.rem_euclid(12) + 1);
    }

    pub fn add(&mut self, s: &str, events: &mut Vec<Event>) {
        let (text, start, end) = parse(s);
        let text = if text.is_empty() { "Event".into() } else { text };
        events.push(Event { day: self.sel, start, end, text, remote: false });
        sort(events);
        self.skip = 0;
    }

    /// La agenda: el día elegido, aunque esté vacío, y los siguientes con algo.
    fn rows(&self, events: &[Event]) -> Vec<Row> {
        let mut out = vec![Row::Day(self.sel)];
        if !events.iter().any(|e| e.day == self.sel) {
            out.push(Row::Nothing);
        }
        let mut last = self.sel;
        for (i, e) in events.iter().enumerate().filter(|(_, e)| e.day >= self.sel) {
            if e.day != last {
                out.push(Row::Day(e.day));
                last = e.day;
            }
            out.push(Row::Event(i));
        }
        out.drain(..self.skip.min(out.len() - 1));
        out
    }

    /// Las filas a la vista, con su borde de arriba y su alto.
    fn placed(&self, events: &[Event]) -> Vec<(Row, f32, f32)> {
        let mut y = LIST.0;
        let mut out = Vec::new();
        for row in self.rows(events) {
            let h = if matches!(row, Row::Event(_)) { EVENT_H } else { DAY_H };
            if y >= LIST.1 {
                break;
            }
            out.push((row, y, h));
            y += h;
        }
        out
    }

    /// El primer día de la cuadrícula: el domingo de la primera semana.
    fn first(&self) -> i32 {
        let one = day_of(self.month.0, self.month.1, 1);
        one - weekday(one)
    }

    pub fn hit(&self, events: &[Event], x: f32, y: f32) -> Option<Hit> {
        if let Some((_, by)) = ARROWS.iter().find(|(ax, _)| (x - ax).hypot(y - ARROW_Y) < 15.0) {
            return Some(Hit::Month(*by));
        }
        if x >= GRID.0 && x < GRID.1 && y >= GRID_Y {
            let day = self.first() + ((y - GRID_Y) / CELL_H) as i32 * 7 + ((x - GRID.0) / CELL_W) as i32;
            return (civil(day).1 == self.month.1).then_some(Hit::Day(day));
        }
        if x < LEFT.0 || x >= LEFT.1 || y >= LIST.1 {
            return None;
        }
        self.placed(events).into_iter().find(|(_, t, h)| y >= *t && y < t + h).and_then(|(row, ..)| match row {
            Row::Event(i) => Some(Hit::Event(i, x > LEFT.1 - 30.0 && !events[i].remote)),
            Row::Day(_) | Row::Nothing => None,
        })
    }

    /// `true` si cambió algún evento (hay que guardar).
    pub fn click(&mut self, events: &mut Vec<Event>, hit: Hit) -> bool {
        match hit {
            Hit::Day(d) => self.select(d),
            Hit::Month(by) => self.turn(by),
            Hit::Event(i, true) if events.get(i).is_some_and(|e| !e.remote) => {
                events.remove(i);
                self.skip = 0;
                return true;
            }
            Hit::Event(..) => {}
        }
        false
    }

    pub fn wheel(&mut self, events: &[Event], x: f32, up: bool) {
        if x >= GRID.0 - 10.0 {
            self.turn(if up { -1 } else { 1 });
        } else if up {
            self.skip = self.skip.saturating_sub(1);
        } else if self.rows(events).len() > 1 {
            self.skip += 1;
        }
    }

    pub unsafe fn paint(&self, p: &Pen, f: &Fmts, events: &[Event], hover: Option<Hit>, draft: bool, note: &str) {
        let (_, _, d) = civil(self.sel);
        text(p, &format!("{} {d} W{}", name(self.sel), week(self.sel)), &f.title, r(LEFT.0, 19.0, LEFT.1, 44.0), HI, 1.0);
        text(p, note, &f.small, r(LEFT.0 + 128.0, 23.0, LEFT.1, 42.0), LO, 1.0);
        p.rt.PushAxisAlignedClip(&r(LEFT.0, LIST.0, LEFT.1, LIST.1), D2D1_ANTIALIAS_MODE_ALIASED);
        for (row, y, _) in self.placed(events) {
            match row {
                Row::Day(day) => {
                    let (_, m, d) = civil(day);
                    let s = format!("{}, {} {d}", name(day), MONTHS[m as usize - 1]);
                    text(p, &s, &f.small, r(LEFT.0, y + 3.0, LEFT.1, y + DAY_H), LO, 1.0);
                }
                Row::Nothing => {
                    text(p, "Nothing planned", &f.body, r(LEFT.0, y, LEFT.1, y + 22.0), LO, 0.7);
                }
                Row::Event(i) => Self::paint_event(p, f, &events[i], y, hover == Some(Hit::Event(i, true)), matches!(hover, Some(Hit::Event(h, _)) if h == i)),
            }
        }
        p.rt.PopAxisAlignedClip();
        if !draft {
            let y = 279.0;
            p.line(v(LEFT.0 + 4.0, y), v(LEFT.0 + 13.0, y), 1.5, LO);
            p.line(v(LEFT.0 + 8.5, y - 4.5), v(LEFT.0 + 8.5, y + 4.5), 1.5, LO);
            text(p, "Type to add, like Lunch 2pm", &f.body, r(LEFT.0 + 25.0, y - 9.5, LEFT.1, y + 12.0), LO, 1.0);
        }
        self.paint_month(p, f, events, hover);
    }

    unsafe fn paint_event(p: &Pen, f: &Fmts, e: &Event, y: f32, hot_x: bool, hot: bool) {
        // El color sale del texto: el mismo evento, siempre igual.
        let c = COLORS[e.text.bytes().fold(0usize, |a, b| a * 31 % 9973 + usize::from(b)) % COLORS.len()];
        let bg = D2D1_ROUNDED_RECT { rect: r(LEFT.0, y, LEFT.1, y + EVENT_H - 5.0), radiusX: 8.0, radiusY: 8.0 };
        p.rt.FillRoundedRectangle(&raw const bg, p.ink(c, if hot { 0.27 } else { 0.2 }));
        p.line(v(LEFT.0 + 2.0, y + 6.0), v(LEFT.0 + 2.0, y + EVENT_H - 11.0), 3.0, c);
        let hot = hot && !e.remote;
        let end = if hot { LEFT.1 - 30.0 } else { LEFT.1 - 10.0 };
        text(p, &e.text, &f.head, r(LEFT.0 + 12.0, y + 4.0, end, y + 24.0), c, 1.0);
        let when = match (e.start, e.end) {
            (Some(a), Some(b)) => format!("{} – {}", hour(a), hour(b)),
            (Some(a), None) => hour(a),
            _ => "All day".into(),
        };
        text(p, &when, &f.small, r(LEFT.0 + 12.0, y + 24.0, end, y + 43.0), HI, 0.62);
        if hot {
            p.cross((LEFT.1 - 15.0, y + 22.0), 3.8, HI, if hot_x { 1.0 } else { 0.6 });
        }
    }

    unsafe fn paint_month(&self, p: &Pen, f: &Fmts, events: &[Event], hover: Option<Hit>) {
        let this_year = civil(self.today).0;
        let label = MONTHS[self.month.1 as usize - 1].to_string();
        let label = if self.month.0 == this_year { label } else { format!("{label} {}", self.month.0) };
        text(p, &label, &f.title, r(GRID.0 + 12.0, 19.0, GRID.1 - 70.0, 44.0), RED, 1.0);
        for (x, by) in ARROWS {
            let e = D2D1_ELLIPSE { point: v(x, ARROW_Y), radiusX: 13.0, radiusY: 13.0 };
            p.rt.FillEllipse(&raw const e, p.ink(HI, if hover == Some(Hit::Month(by)) { 0.2 } else { 0.1 }));
            p.chevron((x, ARROW_Y), 4.0, by as f32, HI);
        }
        for (i, d) in DAYS.iter().enumerate() {
            let x = GRID.0 + i as f32 * CELL_W;
            text(p, &d[..1], &f.small_c, r(x, 51.0, x + CELL_W, 68.0), LO, 0.8);
        }
        let first = self.first();
        for i in 0..42 {
            let day = first + i;
            let (_, m, d) = civil(day);
            if m != self.month.1 {
                continue;
            }
            let (cx, cy) = (GRID.0 + ((i % 7) as f32 + 0.5) * CELL_W, GRID_Y + (i / 7) as f32 * CELL_H + 15.0);
            let e = D2D1_ELLIPSE { point: v(cx, cy), radiusX: 13.0, radiusY: 13.0 };
            if day == self.today {
                p.rt.FillEllipse(&raw const e, p.ink(RED, 1.0));
            } else if hover == Some(Hit::Day(day)) {
                p.rt.FillEllipse(&raw const e, p.ink(HI, 0.12));
            }
            if day == self.sel {
                p.rt.DrawEllipse(&raw const e, p.ink(HI, 0.8), 1.4, None);
            }
            let weekend = matches!(i % 7, 0 | 6) && day != self.today;
            text(p, &d.to_string(), &f.head_c, r(cx - 16.0, cy - 10.0, cx + 16.0, cy + 12.0), if weekend { LO } else { HI }, 1.0);
            if events.iter().any(|e| e.day == day) {
                let dot = D2D1_ELLIPSE { point: v(cx, cy + 16.5), radiusX: 2.0, radiusY: 2.0 };
                p.rt.FillEllipse(&raw const dot, p.ink(LO, 1.0));
            }
        }
    }
}

fn v(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_weeks_and_weekdays() {
        let d = day_of(2026, 12, 16);
        assert_eq!((name(d), week(d), civil(d)), ("WED", 51, (2026, 12, 16)));
        assert_eq!((week(day_of(2027, 1, 1)), week(day_of(2024, 12, 30))), (53, 1));
        assert_eq!(day_of(1970, 1, 1), 0);
        for n in (-800_000..800_000).step_by(37) {
            let (y, m, d) = civil(n);
            assert_eq!(day_of(y, m, d), n);
        }
        assert_eq!(day_of(2028, 3, 1) - day_of(2028, 2, 28), 2);
    }

    #[test]
    fn events_are_written_as_said() {
        let at = |h: u16, m: u16| Some(h * 60 + m);
        for (s, text, start, end) in [
            ("Coffee with Ana 1pm", "Coffee with Ana", at(13, 0), None),
            ("Coffee at 1:30 PM with Ana", "Coffee with Ana", at(13, 30), None),
            ("Design review 11-11:30am", "Design review", at(11, 0), at(11, 30)),
            ("Lunch 11-1pm", "Lunch", at(11, 0), at(13, 0)),
            ("Repaso 9:30-10:30", "Repaso", at(9, 30), at(10, 30)),
            ("Dentista a las 5", "Dentista", at(17, 0), None),
            ("Cena a las 21:15", "Cena", at(21, 15), None),
            ("Buy 3 apples", "Buy 3 apples", None, None),
            ("Plan 2026-2027", "Plan 2026-2027", None, None),
            ("Vuelo 25:00", "Vuelo 25:00", None, None),
            ("ñandú–ñ", "ñandú–ñ", None, None),
            ("12am", "", at(0, 0), None),
        ] {
            assert_eq!(parse(s), (text.to_string(), start, end), "{s}");
        }
        assert_eq!([hour(0), hour(720), hour(810)], ["12:00 AM", "12:00 PM", "1:30 PM"]);
    }

    #[test]
    fn events_survive_saving_and_bad_ones_are_dropped() {
        let mut c = Cal::new();
        c.select(day_of(2026, 12, 16));
        let mut ev = Vec::new();
        c.add("Late 6pm", &mut ev);
        c.add("Early 9am", &mut ev);
        assert_eq!(ev[0].text, "Early");
        assert_eq!(from_json(&to_json(&ev)), ev);
        assert_eq!(from_json(&json!([{"date": "2026-02-31", "text": "x"}, {"date": "x"}, 3])), []);
        assert!(c.click(&mut ev, Hit::Event(0, true)) && ev.len() == 1);
        // Los de Google se ven, pero ni se guardan ni se borran.
        let google = |t: &str| Event { day: c.sel, start: None, end: None, text: t.into(), remote: true };
        let (a, b) = (google("a"), google("b"));
        replace_remote(&mut ev, vec![a]);
        replace_remote(&mut ev, vec![b.clone()]);
        assert_eq!((ev.len(), &ev[0]), (2, &b));
        assert!(!c.click(&mut ev, Hit::Event(0, true)) && ev.len() == 2);
        assert_eq!(from_json(&to_json(&ev)).len(), 1);
    }

    #[test]
    fn a_day_is_hit_where_it_is_drawn() {
        let mut c = Cal::new();
        c.select(day_of(2026, 12, 16));
        // Miércoles, tercera fila.
        assert_eq!(c.hit(&[], GRID.0 + 3.5 * CELL_W, GRID_Y + 2.0 * CELL_H + 15.0), Some(Hit::Day(c.sel)));
        assert_eq!(c.hit(&[], GRID.0 + 5.0, GRID_Y + 5.0), None);
        c.turn(1);
        assert_eq!(c.month, (2027, 1));
        c.turn(-13);
        assert_eq!(c.month, (2025, 12));
    }
}
