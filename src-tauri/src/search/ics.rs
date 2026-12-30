//! Lee un calendario en iCalendar (RFC 5545), el formato que exporta Google:
//! eventos sueltos y repetidos, con sus excepciones y zonas horarias.
//!
//! Los instantes son minutos "de pared" desde el 1 de enero de 1970, cada uno
//! en su zona; solo al final se pasan a la hora de este PC.

use std::collections::{HashMap, HashSet};

use super::cal::{civil, day_of, weekday, Event};

const DAY: i64 = 1440;
/// Tope de eventos, por si el calendario es enorme.
const MAX: usize = 20_000;
/// Tope de vueltas de una repetición (160 años, si es diaria).
const TURNS: i32 = 60_000;

#[derive(Clone, PartialEq, Debug)]
enum Zone {
    Utc,
    /// Sin zona: la hora de donde se esté.
    Float,
    Id(String),
}

#[derive(Clone, PartialEq, Debug)]
struct Stamp {
    wall: i64,
    zone: Zone,
    /// Solo la fecha: todo el día.
    date: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Clone, Debug)]
struct Rule {
    freq: Freq,
    interval: i32,
    count: Option<u32>,
    until: Option<Stamp>,
    /// Cuál del mes (0, todos; -1, el último) y día de la semana.
    by_day: Vec<(i32, i32)>,
    by_month_day: Vec<i32>,
    by_month: Vec<i32>,
    set_pos: Vec<i32>,
    week_start: i32,
}

/// Un cambio de hora: desde cuándo y a cuántos minutos de UTC.
struct Shift {
    start: i64,
    offset: i64,
    rule: Option<Rule>,
}

#[derive(Default)]
struct Raw {
    uid: String,
    text: String,
    start: Option<Stamp>,
    end: Option<Stamp>,
    lasts: Option<i64>,
    rule: Option<Rule>,
    except: Vec<Stamp>,
    extra: Vec<Stamp>,
    /// Sustituye a esta repetición de su evento.
    instead: Option<Stamp>,
    cancelled: bool,
}

/// De UTC a la hora de este PC.
type ToLocal<'a> = &'a dyn Fn(i64) -> i64;

struct Zones(HashMap<String, Vec<Shift>>);

impl Zones {
    fn offset(&self, id: &str, wall: i64) -> Option<i64> {
        let shifts = self.0.get(id)?;
        let last = |s: &Shift| match &s.rule {
            _ if s.start > wall => None,
            // Entre dos cambios iguales pasa un año, o poco más.
            Some(r) => expand(r, s.start, wall - 800 * DAY, wall, r.until.as_ref().map(|u| u.wall)).last().copied(),
            None => Some(s.start),
        };
        let now = shifts.iter().filter_map(|s| Some((last(s)?, s.offset))).max_by_key(|(at, _)| *at);
        now.map(|(_, o)| o).or_else(|| shifts.first().map(|s| s.offset))
    }

    fn local(&self, s: &Stamp, pc: ToLocal) -> i64 {
        match &s.zone {
            _ if s.date => s.wall,
            Zone::Float => s.wall,
            Zone::Utc => pc(s.wall),
            Zone::Id(id) => self.offset(id, s.wall).map_or(s.wall, |o| pc(s.wall - o)),
        }
    }

    /// El final de una repetición, en la hora de pared de su evento.
    fn until(&self, until: &Stamp, zone: &Zone, pc: ToLocal) -> i64 {
        match (until.date, &until.zone, zone) {
            (true, ..) => until.wall + DAY - 1,
            (_, Zone::Utc, Zone::Id(id)) => until.wall + self.offset(id, until.wall).unwrap_or(0),
            (_, Zone::Utc, Zone::Float) => pc(until.wall),
            _ => until.wall,
        }
    }
}

/// Los eventos entre los días `from` y `to`, ya en la hora de este PC. `None`
/// si no es un calendario.
pub fn parse(bytes: &[u8], from: i32, to: i32, pc: ToLocal) -> Option<Vec<Event>> {
    let text = unfold(bytes);
    if !text.trim_start_matches('\u{feff}').trim_start().starts_with("BEGIN:VCALENDAR") {
        return None;
    }
    let (zones, raws) = read(&text);
    // Las repeticiones que tienen su propio evento (movidas o anuladas).
    let moved: HashSet<(&str, i64)> =
        raws.iter().filter_map(|r| Some((r.uid.as_str(), zones.local(r.instead.as_ref()?, pc)))).collect();
    let mut out = Vec::new();
    for r in raws.iter().filter(|r| !r.cancelled) {
        let Some(start) = &r.start else { continue };
        let first = zones.local(start, pc);
        let lasts = match (&r.end, r.lasts) {
            (Some(e), _) => zones.local(e, pc) - first,
            (None, Some(n)) => n,
            (None, None) if start.date => DAY,
            _ => 0,
        };
        let (lo, hi) = ((i64::from(from) - 1) * DAY - lasts.clamp(0, 400 * DAY), (i64::from(to) + 2) * DAY);
        let mut at: Vec<i64> = match &r.rule {
            Some(rule) if r.instead.is_none() => {
                let until = rule.until.as_ref().map(|u| zones.until(u, &start.zone, pc));
                expand(rule, start.wall, lo, hi, until)
                    .into_iter()
                    .map(|wall| zones.local(&Stamp { wall, ..start.clone() }, pc))
                    .collect()
            }
            _ => vec![first],
        };
        if r.instead.is_none() {
            at.extend(r.extra.iter().map(|s| zones.local(s, pc)));
            let except: HashSet<i64> = r.except.iter().map(|s| zones.local(s, pc)).collect();
            at.retain(|t| !except.contains(t) && !moved.contains(&(r.uid.as_str(), *t)));
            at.sort_unstable();
            at.dedup();
        }
        for t in at {
            place(&mut out, &r.text, t, lasts, start.date, (from, to));
            if out.len() >= MAX {
                return Some(out);
            }
        }
    }
    Some(out)
}

/// Apunta un evento en cada día que toca.
fn place(out: &mut Vec<Event>, text: &str, at: i64, lasts: i64, date: bool, (from, to): (i32, i32)) {
    let day = at.div_euclid(DAY) as i32;
    let minute = |t: i64| t.rem_euclid(DAY) as u16;
    // El último día: el final no cuenta (hasta medianoche es el día antes).
    let last = (at + lasts.max(1) - 1).div_euclid(DAY) as i32;
    // Una noche no es "varios días".
    let last = if !date && lasts <= DAY { day } else { last };
    for d in day.max(from)..=last.min(to) {
        let timed = !date && d == day;
        out.push(Event {
            day: d,
            start: timed.then(|| minute(at)),
            end: (timed && lasts > 0 && lasts <= DAY).then(|| minute(at + lasts)),
            text: text.to_string(),
            remote: true,
        });
    }
}

// -- Repeticiones ---------------------------------------------------------------

/// Cuándo toca entre `from` y `to`, empezando en `start`.
fn expand(r: &Rule, start: i64, from: i64, to: i64, until: Option<i64>) -> Vec<i64> {
    let (d0, time) = (start.div_euclid(DAY) as i32, start.rem_euclid(DAY));
    let (y0, m0, md0) = civil(d0);
    let to_day = to.div_euclid(DAY) as i32;
    let mut out = Vec::new();
    let mut seen = 0;
    for n in 0..TURNS {
        let k = n * r.interval;
        // El primer día de esta vuelta y los que podrían tocar.
        let (first, mut days) = match r.freq {
            Freq::Daily => (d0 + k, vec![d0 + k]),
            Freq::Weekly => {
                let w = d0 - (weekday(d0) - r.week_start).rem_euclid(7) + 7 * k;
                let on = |d: &i32| if r.by_day.is_empty() { weekday(*d) == weekday(d0) } else { r.falls_on(*d) };
                (w, (w..w + 7).filter(on).collect())
            }
            Freq::Monthly => {
                let i = y0 * 12 + m0 - 1 + k;
                let (y, m) = (i.div_euclid(12), i.rem_euclid(12) + 1);
                (day_of(y, m, 1), r.in_month(y, m, md0))
            }
            Freq::Yearly => {
                let months: Vec<i32> = match (r.by_month.is_empty(), r.by_month_day.is_empty()) {
                    (false, _) => r.by_month.clone(),
                    (true, false) => (1..=12).collect(),
                    _ => vec![m0],
                };
                (day_of(y0 + k, 1, 1), months.iter().flat_map(|m| r.in_month(y0 + k, *m, md0)).collect())
            }
        };
        if first > to_day {
            break;
        }
        days.retain(|d| r.by_month.is_empty() || r.by_month.contains(&civil(*d).1));
        if r.freq == Freq::Daily {
            days.retain(|d| {
                (r.by_day.is_empty() || r.falls_on(*d)) && (r.by_month_day.is_empty() || r.by_month_day.contains(&civil(*d).2))
            });
        }
        days.sort_unstable();
        days.dedup();
        if !r.set_pos.is_empty() {
            let len = days.len() as i32;
            days = (0..len).filter(|i| r.set_pos.iter().any(|p| *p == i + 1 || *p == i - len)).map(|i| days[i as usize]).collect();
        }
        for d in days.into_iter().filter(|d| *d >= d0) {
            let at = i64::from(d) * DAY + time;
            if at > to || until.is_some_and(|u| at > u) {
                return out;
            }
            if at >= from {
                out.push(at);
            }
            seen += 1;
            if r.count == Some(seen) {
                return out;
            }
        }
    }
    out
}

impl Rule {
    /// `None` si pide algo que no se sabe hacer (Google no lo usa).
    fn parse(s: &str) -> Option<Self> {
        let mut r = Self {
            freq: Freq::Daily,
            interval: 1,
            count: None,
            until: None,
            by_day: Vec::new(),
            by_month_day: Vec::new(),
            by_month: Vec::new(),
            set_pos: Vec::new(),
            week_start: 1,
        };
        let nums = |v: &str| v.split(',').map(|n| n.trim().parse::<i32>().ok()).collect::<Option<Vec<_>>>();
        for part in s.split(';').filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=')?;
            match k {
                "FREQ" => {
                    r.freq = match v {
                        "DAILY" => Freq::Daily,
                        "WEEKLY" => Freq::Weekly,
                        "MONTHLY" => Freq::Monthly,
                        "YEARLY" => Freq::Yearly,
                        _ => return None,
                    }
                }
                "INTERVAL" => r.interval = v.parse().ok().filter(|n| (1..=1000).contains(n))?,
                "COUNT" => r.count = Some(v.parse().ok().filter(|n| *n > 0)?),
                "UNTIL" => r.until = Some(stamp("", v)?),
                "BYDAY" => r.by_day = v.split(',').map(by_day).collect::<Option<_>>()?,
                "BYMONTHDAY" => r.by_month_day = nums(v)?,
                "BYMONTH" => r.by_month = nums(v).filter(|m| m.iter().all(|m| (1..=12).contains(m)))?,
                "BYSETPOS" => r.set_pos = nums(v)?,
                "WKST" => r.week_start = by_day(v)?.1,
                _ => return None,
            }
        }
        let whole_year = r.freq == Freq::Yearly && !r.by_day.is_empty() && r.by_month.is_empty() && r.by_month_day.is_empty();
        (!whole_year).then_some(r)
    }

    fn falls_on(&self, day: i32) -> bool {
        self.by_day.iter().any(|(_, w)| *w == weekday(day))
    }

    fn in_month(&self, y: i32, m: i32, start_day: i32) -> Vec<i32> {
        let one = day_of(y, m, 1);
        let len = if m == 12 { 31 } else { day_of(y, m + 1, 1) - one };
        if !self.by_month_day.is_empty() {
            let day = |n: &i32| if *n < 0 { len + n + 1 } else { *n };
            let ok = |d: &i32| (1..=len).contains(d) && (self.by_day.is_empty() || self.falls_on(one + d - 1));
            return self.by_month_day.iter().map(day).filter(ok).map(|d| one + d - 1).collect();
        }
        if self.by_day.is_empty() {
            return if start_day <= len { vec![one + start_day - 1] } else { Vec::new() };
        }
        let mut out = Vec::new();
        for (nth, w) in &self.by_day {
            let all: Vec<i32> = (one..one + len).filter(|d| weekday(*d) == *w).collect();
            match *nth {
                0 => out.extend(all),
                n if n > 0 => out.extend(all.get(n as usize - 1)),
                n => out.extend(all.iter().rev().nth(n.unsigned_abs() as usize - 1)),
            }
        }
        out
    }
}

/// "MO", "2TU", "-1SU".
fn by_day(s: &str) -> Option<(i32, i32)> {
    let s = s.trim();
    let cut = s.len().checked_sub(2).filter(|c| s.is_char_boundary(*c))?;
    let (n, d) = s.split_at(cut);
    let w = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"].iter().position(|x| *x == d)?;
    Some((if n.is_empty() { 0 } else { n.parse().ok().filter(|n: &i32| n.abs() <= 53)? }, w as i32))
}

// -- El texto -------------------------------------------------------------------

/// Junta las líneas partidas. En bytes: el corte puede caer dentro de una letra.
fn unfold(b: &[u8]) -> String {
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    for line in b.split(|c| *c == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some((b' ' | b'\t', rest)) = line.split_first() {
            out.pop();
            out.extend_from_slice(rest);
        } else {
            out.extend_from_slice(line);
        }
        out.push(b'\n');
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// "DTSTART;TZID=Europe/Madrid:2026..." → nombre, parámetros y valor.
fn property(line: &str) -> Option<(&str, &str, &str)> {
    let mut quoted = false;
    let colon = line.find(|c| {
        quoted ^= c == '"';
        c == ':' && !quoted
    })?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let (name, params) = head.split_once(';').unwrap_or((head, ""));
    Some((name, params, value))
}

fn stamp(params: &str, v: &str) -> Option<Stamp> {
    let v = v.trim();
    if !v.is_ascii() || v.len() < 8 {
        return None;
    }
    let num = |a: usize, b: usize| v.get(a..b).filter(|s| s.bytes().all(|c| c.is_ascii_digit()))?.parse::<i32>().ok();
    let (y, m, d) = (num(0, 4)?, num(4, 6)?, num(6, 8)?);
    if !(1600..=9000).contains(&y) || civil(day_of(y, m.clamp(1, 12), d)) != (y, m, d) {
        return None;
    }
    let day = i64::from(day_of(y, m, d)) * DAY;
    if v.len() == 8 {
        return Some(Stamp { wall: day, zone: Zone::Float, date: true });
    }
    let (h, min) = (num(9, 11).filter(|h| *h < 24)?, num(11, 13).filter(|m| *m < 60)?);
    let id = params.split(';').find_map(|p| p.strip_prefix("TZID="));
    let zone = match id {
        _ if v.ends_with('Z') => Zone::Utc,
        Some(id) => Zone::Id(id.trim_matches('"').to_string()),
        None => Zone::Float,
    };
    Some(Stamp { wall: day + i64::from(h * 60 + min), zone, date: false })
}

/// "P1DT2H30M" → minutos.
fn duration(s: &str) -> Option<i64> {
    let mut n = 0i64;
    let mut total = 0i64;
    for c in s.trim().trim_start_matches('+').strip_prefix('P')?.chars() {
        let unit = match c {
            '0'..='9' => {
                n = n.checked_mul(10)?.checked_add(i64::from(c as u32 - '0' as u32))?;
                continue;
            }
            'T' => continue,
            'W' => 7 * DAY,
            'D' => DAY,
            'H' => 60,
            'M' => 1,
            'S' => 0,
            _ => return None,
        };
        total = total.checked_add(n.checked_mul(unit)?)?;
        n = 0;
    }
    Some(total)
}

/// "+0530" → 330.
fn offset(s: &str) -> Option<i64> {
    let s = s.trim();
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let n = s.get(1..5)?.parse::<i64>().ok()?;
    Some(sign * (n / 100 * 60 + n % 100))
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => match it.next() {
                Some('n' | 'N') => out.push(' '),
                Some(c) => out.push(c),
                None => {}
            },
            c => out.push(c),
        }
    }
    let out: String = out.trim().chars().take(200).collect();
    if out.is_empty() { "(No title)".into() } else { out }
}

fn read(text: &str) -> (Zones, Vec<Raw>) {
    let mut zones = HashMap::new();
    let mut raws = Vec::new();
    let mut path: Vec<&str> = Vec::new();
    let (mut id, mut shifts, mut shift) = (String::new(), Vec::new(), (None, None, None));
    let mut raw = Raw::default();
    for line in text.lines() {
        let Some((name, params, value)) = property(line) else { continue };
        match name {
            "BEGIN" => {
                path.push(value.trim());
                match value.trim() {
                    "VEVENT" => raw = Raw { text: "(No title)".into(), ..Raw::default() },
                    "STANDARD" | "DAYLIGHT" => shift = (None, None, None),
                    _ => {}
                }
                continue;
            }
            "END" => {
                path.pop();
                match value.trim() {
                    "VEVENT" => raws.push(std::mem::take(&mut raw)),
                    "VTIMEZONE" => {
                        zones.insert(std::mem::take(&mut id), std::mem::take(&mut shifts));
                    }
                    "STANDARD" | "DAYLIGHT" => {
                        if let (Some(start), Some(offset), rule) = std::mem::take(&mut shift) {
                            shifts.push(Shift { start, offset, rule });
                        }
                    }
                    _ => {}
                }
                continue;
            }
            _ => {}
        }
        // Lo de dentro de un aviso (VALARM) no es del evento.
        match path.last() {
            Some(&"VEVENT") => raw.set(name, params, value),
            Some(&"VTIMEZONE") if name == "TZID" => id = value.trim().to_string(),
            Some(&("STANDARD" | "DAYLIGHT")) => match name {
                "DTSTART" => shift.0 = stamp("", value).map(|s| s.wall),
                "TZOFFSETTO" => shift.1 = offset(value),
                "RRULE" => shift.2 = Rule::parse(value),
                _ => {}
            },
            _ => {}
        }
    }
    (Zones(zones), raws)
}

impl Raw {
    fn set(&mut self, name: &str, params: &str, value: &str) {
        let list = || value.split(',').filter_map(|v| stamp(params, v));
        match name {
            "UID" => self.uid = value.trim().to_string(),
            "SUMMARY" => self.text = unescape(value),
            "DTSTART" => self.start = stamp(params, value),
            "DTEND" => self.end = stamp(params, value),
            "DURATION" => self.lasts = duration(value),
            "RRULE" => self.rule = Rule::parse(value),
            "EXDATE" => self.except.extend(list()),
            "RDATE" => self.extra.extend(list()),
            "RECURRENCE-ID" => self.instead = stamp(params, value),
            "STATUS" => self.cancelled = value.trim() == "CANCELLED",
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MADRID: &str = "BEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\nBEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nDTSTART:19700329T020000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\nBEGIN:STANDARD\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nDTSTART:19701025T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n";

    /// Lo leído de `body` en 2026, con el PC a `pc` minutos de UTC.
    fn year(body: &str, pc: i64) -> Vec<String> {
        let s = format!("BEGIN:VCALENDAR\r\n{MADRID}{body}END:VCALENDAR\r\n");
        let mut ev = parse(s.as_bytes(), day_of(2026, 1, 1), day_of(2026, 12, 31), &|t| t + pc).unwrap_or_default();
        ev.sort_by_key(|e| (e.day, e.start));
        ev.iter()
            .map(|e| {
                let (_, m, d) = civil(e.day);
                let t = |t: Option<u16>| t.map_or("-".into(), |t| format!("{}:{:02}", t / 60, t % 60));
                format!("{m}/{d} {} {} {}", t(e.start), t(e.end), e.text)
            })
            .collect()
    }

    fn event(lines: &str) -> String {
        format!("BEGIN:VEVENT\r\nUID:a\r\nSUMMARY:x\r\n{lines}\r\nBEGIN:VALARM\r\nSUMMARY:no\r\nEND:VALARM\r\nEND:VEVENT\r\n")
    }

    #[test]
    fn single_events_come_in_this_pcs_time() {
        assert_eq!(year(&event("DTSTART:20261216T110000Z\r\nDTEND:20261216T113000Z"), 60), ["12/16 12:00 12:30 x"]);
        // De noche, cambia de día.
        assert_eq!(year(&event("DTSTART:20261216T233000Z\r\nDURATION:PT1H"), 60), ["12/17 0:30 1:30 x"]);
        assert_eq!(year(&event("DTSTART;VALUE=DATE:20261224\r\nDTEND;VALUE=DATE:20261226"), -300), ["12/24 - - x", "12/25 - - x"]);
        assert_eq!(year(&event("DTSTART:20261216T100000Z\r\nSTATUS:CANCELLED"), 0).len(), 0);
    }

    #[test]
    fn repeated_events_follow_daylight_saving() {
        // Las 10 de Madrid son las 9 UTC en invierno y las 8 en verano.
        let e = event("DTSTART;TZID=Europe/Madrid:20260327T100000\r\nDTEND;TZID=Europe/Madrid:20260327T110000\r\nRRULE:FREQ=DAILY;COUNT=4\r\nEXDATE;TZID=Europe/Madrid:20260328T100000");
        assert_eq!(year(&e, 0), ["3/27 9:00 10:00 x", "3/29 8:00 9:00 x", "3/30 8:00 9:00 x"]);
        let e = event("DTSTART;TZID=Europe/Madrid:20261023T100000\r\nRRULE:FREQ=WEEKLY;UNTIL=20261030T090000Z");
        assert_eq!(year(&e, 0), ["10/23 8:00 - x", "10/30 9:00 - x"]);
    }

    #[test]
    fn a_moved_or_cancelled_repeat_replaces_the_original() {
        let e = event("DTSTART:20261201T090000Z\r\nRRULE:FREQ=WEEKLY;BYDAY=TU,TH;COUNT=4")
            + &event("DTSTART:20261204T100000Z\r\nRECURRENCE-ID:20261203T090000Z").replace(":x", ":moved")
            + &event("DTSTART:20261208T090000Z\r\nRECURRENCE-ID:20261208T090000Z\r\nSTATUS:CANCELLED");
        assert_eq!(year(&e, 0), ["12/1 9:00 - x", "12/4 10:00 - moved", "12/10 9:00 - x"]);
    }

    #[test]
    fn every_kind_of_repeat() {
        let days = |start: &str, rule: &str| {
            let v = year(&event(&format!("DTSTART;VALUE=DATE:{start}\r\nRRULE:{rule}")), 0);
            v.iter().map(|s| s.split(' ').next().unwrap_or_default().to_string()).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(days("20260131", "FREQ=MONTHLY;COUNT=3"), "1/31 3/31 5/31");
        assert_eq!(days("20260113", "FREQ=MONTHLY;BYDAY=2TU;COUNT=3"), "1/13 2/10 3/10");
        assert_eq!(days("20260130", "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1;COUNT=2"), "1/30 2/27");
        assert_eq!(days("20260131", "FREQ=MONTHLY;BYMONTHDAY=-1;COUNT=3"), "1/31 2/28 3/31");
        assert_eq!(days("20260105", "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,SU;COUNT=4"), "1/5 1/11 1/19 1/25");
        assert_eq!(days("20260105", "FREQ=WEEKLY;INTERVAL=2;WKST=SU;BYDAY=MO,SU;COUNT=4"), "1/5 1/18 1/19 2/1");
        assert_eq!(days("20000229", "FREQ=YEARLY"), "");
        assert_eq!(days("19900612", "FREQ=YEARLY"), "6/12");
        assert_eq!(days("20260101", "FREQ=DAILY;INTERVAL=10;UNTIL=20260121"), "1/1 1/11 1/21");
        // Lo que no se entiende se enseña una vez.
        assert_eq!(days("20260303", "FREQ=YEARLY;BYWEEKNO=3"), "3/3");
    }

    #[test]
    fn folded_and_escaped_text() {
        let e = "BEGIN:VEVENT\r\nDTSTART:20260101T100000\r\nSUMMARY;LANGUAGE=\"a:b\":Caf\u{e9}\\, t\r\n \u{e9}\\ny m\\\\s\r\nEND:VEVENT\r\n";
        assert_eq!(year(e, 0), ["1/1 10:00 - Café, té y m\\s"]);
        // Una letra partida entre dos líneas.
        assert_eq!(unfold(b"a\xc3\r\n \xa9b"), "a\u{e9}b\n");
    }

    #[test]
    fn junk_never_breaks_it() {
        assert!(parse(b"<html>", 0, 1, &|t| t).is_none());
        for l in ["DTSTART:20260230T100000", "DTSTART:2026", "DTSTART;TZID=:9", "DTSTART:20260101T990000Z", "DTSTART:ñ2026010"] {
            assert_eq!(year(&event(l), 0).len(), 0, "{l}");
        }
        for r in ["FREQ=DAILY;INTERVAL=0", "FREQ=WEEKLY;BYDAY=ñ", "COUNT", "FREQ=MONTHLY;BYDAY=-9MO"] {
            assert!(year(&event(&format!("DTSTART:20260101T100000Z\r\nRRULE:{r}")), 0).len() <= 1, "{r}");
        }
        assert_eq!(duration("P99999999999999999999D"), None);
    }
}
