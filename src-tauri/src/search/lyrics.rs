//! La letra de lo que suena. Con Apple Music la da su propia página
//! (`media::page_lyrics`); si no, sale de `LRCLIB` (abierto y sin clave), y solo
//! si se encendió en el notch: manda fuera el título y el artista.

use serde_json::Value;
use windows::core::HSTRING;
use windows::Win32::System::Com::Urlmon::URLOpenBlockingStreamW;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IStream, COINIT_MULTITHREADED};

const API: &str = "https://lrclib.net/api";
const MAX_BYTES: usize = 2 << 20;
/// Lo que puede variar la duración para fiarse de los tiempos.
const SAME_SONG: f64 = 8.0;
/// Letras que caben en la columna del notch.
const WIDE: usize = 34;
/// Lo más despacio que se canta (s por letra): si hay un hueco hasta el verso
/// siguiente, no se reparte entre los trozos.
const SLOWEST: f32 = 0.09;

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Lyrics {
    /// Cuándo empieza cada línea (s) y su texto. Sin tiempos, todo a cero.
    pub lines: Vec<(f32, String)>,
    pub synced: bool,
    /// Vino de `LRCLIB`, no del reproductor.
    pub online: bool,
}

impl Lyrics {
    /// La línea que se canta en `pos`.
    pub fn at(&self, pos: f32) -> usize {
        self.lines.partition_point(|(t, _)| *t <= pos + 0.15).saturating_sub(1)
    }

    /// Parte los versos que no caben en una línea. Con tiempos, cada trozo se
    /// enciende cuando le toca, contando que se canta a ritmo parejo.
    pub fn wrapped(mut self) -> Self {
        let lines = std::mem::take(&mut self.lines);
        let next: Vec<f32> = lines.iter().skip(1).map(|l| l.0).chain([f32::MAX]).collect();
        for ((t, s), next) in lines.into_iter().zip(next) {
            let all = s.chars().count() as f32;
            let lasts = if self.synced { (next - t).clamp(0.0, all * SLOWEST) } else { 0.0 };
            let mut sung = 0.0;
            for piece in pieces(&s) {
                let n = piece.chars().count() as f32;
                self.lines.push((t + lasts * sung / all.max(1.0), piece));
                sung += n + 1.0;
            }
        }
        self
    }

    /// Texto LRC: `[mm:ss.xx] línea`, quizá con varios tiempos por línea.
    fn from_lrc(s: &str) -> Self {
        let mut lines = Vec::new();
        for l in s.lines() {
            let (mut rest, mut times) = (l.trim(), Vec::new());
            while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
                let Some(t) = stamp(tag) else { break };
                times.push(t);
                rest = after.trim_start();
            }
            lines.extend(times.into_iter().map(|t| (t, clean_line(rest))));
        }
        lines.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self { synced: !lines.is_empty(), lines, online: true }
    }

    /// Lo que cuenta la página del reproductor.
    pub fn from_page(lines: Vec<(f32, String)>) -> Self {
        Self { synced: lines.iter().any(|(t, _)| *t > 0.0), lines, online: false }
    }

    fn plain(s: &str) -> Self {
        Self { lines: s.trim().lines().map(|l| (0.0, l.trim().to_string())).collect(), synced: false, online: true }
    }
}

/// `s` en trozos de `WIDE` letras como mucho y de largo parecido, sin partir palabras.
fn pieces(s: &str) -> Vec<String> {
    let all = s.chars().count();
    let room = all.div_ceil(all.div_ceil(WIDE).max(1));
    let mut out = vec![String::new()];
    for w in s.split_whitespace() {
        let last = out.last().map_or(0, |l| l.chars().count());
        let long = last + 1 + w.chars().count();
        // Un poco más de lo justo, para no dejar una palabra suelta al final.
        if last > 0 && (long > WIDE || last >= room) {
            out.push(w.to_string());
        } else if let Some(l) = out.last_mut() {
            if last > 0 {
                l.push(' ');
            }
            l.push_str(w);
        }
    }
    out
}

fn clean_line(s: &str) -> String {
    if s.is_empty() { "♪".into() } else { s.chars().take(200).collect() }
}

fn stamp(tag: &str) -> Option<f32> {
    let (m, s) = tag.split_once(':')?;
    let (m, s) = (m.parse::<u16>().ok()?, s.parse::<f32>().ok()?);
    (0.0..60.0).contains(&s).then(|| f32::from(m) * 60.0 + s)
}

/// Bloquea: solo desde un hilo propio.
pub fn fetch(title: &str, artist: &str, dur: f64) -> Option<Lyrics> {
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("MUSICRG_NOOK_LYRICS") {
        return Some(Lyrics::from_lrc(&std::fs::read_to_string(p).ok()?));
    }
    // SAFETY: hilo propio; COM se abre y se cierra aquí mismo, emparejado.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let out = tries(title, artist).iter().find_map(|(t, a)| {
            let url = format!("{API}/search?track_name={}&artist_name={}", encode(t), encode(a));
            best(&serde_json::from_slice(&read(&url)?).ok()?, dur)
        });
        CoUninitialize();
        out
    }
}

/// Qué buscar: lo que dice la app y, si es un vídeo ("Artista - Canción"),
/// lo que se deduce de su título.
fn tries(title: &str, artist: &str) -> Vec<(String, String)> {
    let title = clean_title(title);
    let artist = artist.trim().trim_end_matches(" - Topic").trim_end_matches("VEVO").trim();
    let mut out = Vec::new();
    if !artist.is_empty() {
        out.push((title.clone(), artist.to_string()));
    }
    if let Some((a, t)) = title.split_once(" - ") {
        out.push((t.trim().to_string(), a.trim().to_string()));
    }
    out
}

/// Quita los "(Official Video)", "[Lyrics]"... de los títulos de vídeo.
fn clean_title(s: &str) -> String {
    const NOISE: [&str; 6] = ["official", "video", "audio", "lyric", "visualizer", "letra"];
    let mut out = s.to_string();
    let mut from = 0;
    while let Some(a) = out[from..].find(['(', '[']).map(|i| i + from) {
        let Some(b) = out[a..].find([')', ']']).map(|i| i + a) else { break };
        let inside = out[a..=b].to_lowercase();
        if NOISE.iter().any(|n| inside.contains(n)) {
            out.replace_range(a..=b, "");
            from = a;
        } else {
            from = b + 1;
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// La mejor respuesta: con tiempos y de la misma duración; si no, sin tiempos.
fn best(found: &Value, dur: f64) -> Option<Lyrics> {
    let list = found.as_array()?;
    let text = |v: &Value, k: &str| v[k].as_str().filter(|s| !s.trim().is_empty()).map(String::from);
    let off = |v: &Value| if dur > 0.0 { (v["duration"].as_f64().unwrap_or(0.0) - dur).abs() } else { 0.0 };
    list.iter()
        .filter(|v| off(v) <= SAME_SONG)
        .filter_map(|v| Some((off(v), Lyrics::from_lrc(&text(v, "syncedLyrics")?))))
        .filter(|(_, l)| l.synced)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, l)| l)
        .or_else(|| list.iter().find_map(|v| text(v, "plainLyrics")).map(|s| Lyrics::plain(&s)))
}

fn encode(s: &str) -> String {
    use std::fmt::Write;
    s.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

/// # Safety
/// COM tiene que estar iniciado en el hilo que llama.
unsafe fn read(url: &str) -> Option<Vec<u8>> {
    let mut stream: Option<IStream> = None;
    URLOpenBlockingStreamW(None, &HSTRING::from(url), &raw mut stream, 0, None).ok()?;
    let stream = stream?;
    let (mut out, mut buf) = (Vec::new(), vec![0u8; 32 << 10]);
    while out.len() < MAX_BYTES {
        let mut n = 0u32;
        let r = stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&raw mut n));
        out.extend_from_slice(&buf[..n as usize]);
        if r.is_err() || n == 0 {
            break;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_timed_lines_in_order() {
        let l = Lyrics::from_lrc("[ar: someone]\n[00:10.50] two\n[00:01.00][01:05.25] one\n[00:12.00]\nno time");
        let texts: Vec<_> = l.lines.iter().map(|(t, s)| (*t, s.as_str())).collect();
        assert_eq!(texts, [(1.0, "one"), (10.5, "two"), (12.0, "♪"), (65.25, "one")]);
        assert_eq!((l.at(0.0), l.at(5.0), l.at(10.4), l.at(999.0)), (0, 0, 1, 3));
        assert!(!Lyrics::from_lrc("nothing").synced);
        assert_eq!(Lyrics::default().at(5.0), 0);
    }

    #[test]
    fn page_lyrics_know_if_they_are_timed() {
        let l = |a, b| Lyrics::from_page(vec![(a, "one".into()), (b, "two".into())]);
        assert!(l(0.0, 4.0).synced && !l(0.0, 0.0).synced && !l(0.0, 4.0).online);
        assert_eq!(l(0.0, 4.0).at(5.0), 1);
    }

    #[test]
    fn long_lines_are_split_and_lit_in_turn() {
        let long = "one two three four five six seven eight nine ten eleven twelve";
        let l = Lyrics::from_page(vec![(10.0, long.into()), (14.0, "short".into())]).wrapped();
        assert_eq!(l.lines.len(), 3);
        assert!(l.lines.iter().all(|(_, s)| s.chars().count() <= WIDE));
        assert_eq!(format!("{} {}", l.lines[0].1, l.lines[1].1), long);
        assert!((l.lines[0].0 - 10.0).abs() < 0.01 && l.lines[1].0 > 11.0 && l.lines[1].0 < 13.0);
        assert_eq!(l.lines[2], (14.0, "short".to_string()));
        let plain = Lyrics::plain(long).wrapped();
        assert!(plain.lines.len() == 2 && plain.lines[1].0 == 0.0 && !plain.synced);
        assert_eq!(Lyrics::plain("a\n\nb").wrapped().lines.len(), 3, "keeps the blank line between verses");
    }

    #[test]
    fn prefers_timed_lyrics_of_the_same_length() {
        let v = json!([
            {"duration": 300.0, "syncedLyrics": "[00:01.00] live", "plainLyrics": "live"},
            {"duration": 201.0, "syncedLyrics": "[00:01.00] studio", "plainLyrics": "studio"},
        ]);
        assert_eq!(best(&v, 200.0).map(|l| l.lines[0].1.clone()).as_deref(), Some("studio"));
        assert_eq!(best(&v, 100.0).map(|l| l.synced), Some(false));
        assert_eq!(best(&json!([]), 100.0), None);
        assert_eq!(best(&json!({"code": 404}), 100.0), None);
    }

    #[test]
    fn video_titles_become_songs() {
        assert_eq!(clean_title("Band - Song (Official Video) [HD Audio]"), "Band - Song");
        assert_eq!(clean_title("Song (Part 2)"), "Song (Part 2)");
        assert_eq!(clean_title("Canción (oficial"), "Canción (oficial");
        let t = tries("Band - Song (Lyric Video)", "BandVEVO");
        assert_eq!(t, [("Band - Song".to_string(), "Band".to_string()), ("Song".to_string(), "Band".to_string())]);
        assert_eq!(encode("a b&ñ"), "a%20b%26%C3%B1");
    }

    /// `cargo test real_service -- --ignored --nocapture`
    #[test]
    #[ignore = "sale a internet"]
    fn real_service() {
        let l = fetch("Bohemian Rhapsody", "Queen", 354.0).unwrap_or_default();
        println!("synced={} lines={}", l.synced, l.lines.len());
        assert!(l.synced && l.lines.len() > 20);
    }
}
