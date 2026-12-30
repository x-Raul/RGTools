//! Lo que se dijo con Av Pág: ¿abrir una app o buscar? Y, si es abrir,
//! ¿hay una app que encaje sin dudas? Todo puro: la ventana solo lo aplica.

use super::index::Hit;
use crate::ai::nl::fold;

/// Qué hacer con lo dicho.
#[derive(Debug, PartialEq, Eq)]
pub enum Intent {
    /// Abrir la app con este nombre.
    Open(String),
    /// Escribir esto en la caja.
    Search(String),
    /// No se dijo nada útil ("abre" a secas).
    Nothing,
}

const OPEN: &[&str] = &["abre", "abrir", "abreme", "lanza", "ejecuta", "inicia", "pon", "open", "launch", "start"];
const SEARCH: &[&str] = &["busca", "buscar", "buscame", "encuentra", "search", "find"];
const ARTICLES: &[&str] = &["el", "la", "los", "las", "un", "una", "the"];

/// Lo dicho → abrir o buscar. El texto que queda conserva lo original.
pub fn intent(text: &str) -> Intent {
    let words: Vec<&str> = text.split_whitespace().collect();
    let Some(first) = words.first() else { return Intent::Nothing };
    let first = fold(first.trim_matches(|c: char| !c.is_alphanumeric()));
    let rest = |skip_articles: bool| {
        let mut r = &words[1..];
        while skip_articles && r.first().is_some_and(|w| ARTICLES.contains(&fold(w).as_str())) {
            r = &r[1..];
        }
        r.join(" ")
    };
    let (open, rest) = if OPEN.contains(&first.as_str()) {
        (true, rest(true))
    } else if SEARCH.contains(&first.as_str()) {
        (false, rest(false))
    } else {
        (false, words.join(" "))
    };
    match (open, rest.is_empty()) {
        (_, true) => Intent::Nothing,
        (true, false) => Intent::Open(rest),
        (false, false) => Intent::Search(rest),
    }
}

const TIMER: &[&str] = &["timer", "temporizador", "cronometro"];
/// Palabras que pueden acompañar; con cualquier otra ("timer app") es una búsqueda.
const TIMER_FILL: &[&str] = &[
    "set", "start", "put", "create", "a", "an", "the", "for", "of", "and", "me", "please", "pon", "ponme", "inicia", "empieza", "crea", "un", "una",
    "el", "la", "de", "para", "por", "y", "favor",
];

/// "timer 3", "set a timer for 1 hour 30 minutes", "pon un temporizador de
/// media hora" → segundos y para qué. Sin unidad, minutos. Las palabras de más
/// ("timer 3 min coffee") son su nombre, pero solo si la unidad se dijo: si
/// no, "timer 2 final" es una búsqueda.
pub fn timer(text: &str) -> Option<(u32, String)> {
    let mut label: Vec<&str> = Vec::new();
    let mut unit_said = false;
    let words = text.split(|c: char| c.is_whitespace() || c == '-').map(|w| w.trim_matches(|c: char| !c.is_alphanumeric())).filter(|w| !w.is_empty());
    let (mut total, mut num, mut half, mut named) = (0u32, None::<u32>, false, false);
    for said in words {
        let folded = fold(said);
        let w = folded.as_str();
        // "30s", "5min": el número pegado a la unidad.
        let cut = w.find(|c: char| !c.is_ascii_digit()).unwrap_or(w.len());
        let (n, w) = w.split_at(cut);
        if let Some(n) = number(n) {
            if num.is_some() {
                return None;
            }
            num = Some(n);
        }
        let unit = match w {
            "" => continue,
            "h" | "hour" | "hours" | "hora" | "horas" => 3600,
            "m" | "min" | "mins" | "minute" | "minutes" | "minuto" | "minutos" => 60,
            "s" | "sec" | "secs" | "second" | "seconds" | "segundo" | "segundos" => 1,
            "half" | "media" | "medio" => {
                half = true;
                continue;
            }
            _ if TIMER.contains(&w) => {
                named = true;
                continue;
            }
            _ if number(w).is_some() => {
                // "un temporizador", "a timer": artículos, no cifras.
                if num.is_none() {
                    num = number(w);
                }
                continue;
            }
            _ if TIMER_FILL.contains(&w) => continue,
            // "3x" no es ni una cifra ni un nombre.
            _ if cut > 0 => return None,
            _ => {
                label.push(said);
                continue;
            }
        };
        unit_said = true;
        let n = if half { None } else { Some(num.unwrap_or(1)) };
        total = total.checked_add(n.map_or(Some(unit / 2), |n| n.checked_mul(unit))?)?;
        (num, half) = (None, false);
    }
    if let Some(n) = num {
        total = total.checked_add(n.checked_mul(60)?)?;
    }
    let ok = named && (1..=86_400).contains(&total) && (unit_said || label.is_empty());
    ok.then(|| (total, label.join(" ").chars().take(40).collect()))
}

/// Cifras, o los números que se suelen decir (ya sin acentos).
fn number(w: &str) -> Option<u32> {
    const WORDS: [(&str, &str, u32); 16] = [
        ("one", "uno", 1),
        ("two", "dos", 2),
        ("three", "tres", 3),
        ("four", "cuatro", 4),
        ("five", "cinco", 5),
        ("six", "seis", 6),
        ("seven", "siete", 7),
        ("eight", "ocho", 8),
        ("nine", "nueve", 9),
        ("ten", "diez", 10),
        ("fifteen", "quince", 15),
        ("twenty", "veinte", 20),
        ("thirty", "treinta", 30),
        ("forty", "cuarenta", 40),
        ("fifty", "cincuenta", 50),
        ("sixty", "sesenta", 60),
    ];
    w.parse().ok().or_else(|| WORDS.iter().find(|(en, es, _)| w == *en || w == *es).map(|(.., n)| *n))
}

/// 5400 → "1 h 30 min".
pub fn spoken(secs: u32) -> String {
    let parts = [(secs / 3600, "h"), (secs / 60 % 60, "min"), (secs % 60, "s")];
    parts.iter().filter(|(n, _)| *n > 0).map(|(n, u)| format!("{n} {u}")).collect::<Vec<_>>().join(" ")
}

/// Un programa: acceso directo, ejecutable o app de ClickOnce/web.
pub fn is_app(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    [".lnk", ".exe", ".appref-ms", ".url"].iter().any(|e| l.ends_with(e))
}

/// La app que encaja sin dudas con lo dicho: la única que se llama igual
/// o, si ninguna, la única que empieza por ello.
pub fn clear_app(apps: &[Hit], said: &str) -> Option<usize> {
    let said = fold(said.trim());
    if said.is_empty() {
        return None;
    }
    let stems: Vec<String> = apps
        .iter()
        .map(|h| {
            let name = &h.path[h.name_at..];
            fold(name.rfind('.').map_or(name, |d| &name[..d]))
        })
        .collect();
    let only = |f: &dyn Fn(&str) -> bool| {
        let mut it = stems.iter().enumerate().filter(|(_, s)| f(s));
        match (it.next(), it.next()) {
            (Some((i, _)), None) => Some(Some(i)),
            (Some(_), Some(_)) => Some(None),
            _ => None,
        }
    };
    match only(&|s| s == said) {
        Some(found) => found,
        None => only(&|s| s.starts_with(&said)).flatten(),
    }
}

/// `WM_KEYDOWN` de verdad, no la repetición de una tecla mantenida (bit 30).
pub fn first_press(lparam: isize) -> bool {
    lparam & (1 << 30) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timers_in_both_languages() {
        for (said, secs) in [
            ("Start a timer for 3 minutes.", 180),
            ("Set a timer for one hour and 30 minutes", 5400),
            ("Pon un temporizador de tres minutos", 180),
            ("Pon un temporizador de media hora.", 1800),
            ("temporizador de una hora", 3600),
            ("timer 5", 300),
            ("timer 90s", 90),
            ("half an hour timer", 1800),
            ("3-minute timer", 180),
        ] {
            assert_eq!(timer(said), Some((secs, String::new())), "{said}");
        }
        assert_eq!(timer("Start a 3 minute timer for Coffee"), Some((180, "Coffee".into())));
        assert_eq!(timer("pon un temporizador de 10 min para la Pasta"), Some((600, "Pasta".into())));
        for said in ["timer", "timer app", "timer.rs", "3 minutes", "timer 0", "timer 99999999999", "timer 4000000 hours", "timer 2 3", "timer 2 final", "timer 3x min", ""] {
            assert_eq!(timer(said), None, "{said}");
        }
        assert_eq!((spoken(5400), spoken(180), spoken(61)), ("1 h 30 min".into(), "3 min".into(), "1 min 1 s".into()));
    }

    fn hit(p: &str) -> Hit {
        Hit { path: p.into(), name_at: p.rfind('\\').map_or(0, |i| i + 1), mark: (0, 0), dir: false, score: 0 }
    }

    #[test]
    fn intent_open() {
        assert_eq!(intent("abre spotify"), Intent::Open("spotify".into()));
        assert_eq!(intent("ábreme el excel"), Intent::Open("excel".into()));
        assert_eq!(intent("Launch Steam"), Intent::Open("Steam".into()));
    }

    #[test]
    fn intent_open_without_target() {
        assert_eq!(intent("abre"), Intent::Nothing);
        assert_eq!(intent("ábreme el"), Intent::Nothing);
    }

    #[test]
    fn intent_search() {
        assert_eq!(intent("busca la factura de la luz"), Intent::Search("la factura de la luz".into()));
        assert_eq!(intent("fotos de la playa"), Intent::Search("fotos de la playa".into()));
        assert_eq!(intent("ponencia final"), Intent::Search("ponencia final".into()));
    }

    #[test]
    fn clear_app_single() {
        let b = [hit(r"C:\x\Spotify.lnk"), hit(r"C:\x\Steam.lnk")];
        assert_eq!(clear_app(&b, "spotify"), Some(0));
        let a = [hit(r"C:\x\Spotify Helper.exe"), hit(r"C:\x\Spotify.lnk")];
        assert_eq!(clear_app(&a, "spotify"), Some(1));
        let c = [hit(r"C:\x\Spotify Helper.exe"), hit(r"C:\y\Spotify Beta.lnk")];
        assert_eq!(clear_app(&c, "spotify"), None);
        assert_eq!(clear_app(&[hit(r"C:\x\Visual Studio Code.lnk")], "visual"), Some(0));
    }

    #[test]
    fn clear_app_ambiguous() {
        let a = [hit(r"C:\a\Excel.lnk"), hit(r"C:\b\Excel.lnk")];
        assert_eq!(clear_app(&a, "excel"), None);
        assert_eq!(clear_app(&[], "excel"), None);
    }

    #[test]
    fn apps_by_extension() {
        assert!(is_app(r"C:\x\Steam.LNK"));
        assert!(is_app(r"C:\x\a.appref-ms"));
        assert!(!is_app(r"C:\x\notes.txt"));
    }

    #[test]
    fn repeat_flag() {
        assert!(first_press(0x0001_0001));
        assert!(!first_press(0x4001_0001));
    }
}
