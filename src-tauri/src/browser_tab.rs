//! La pestaña del navegador que suena cuando Windows no la cuenta.
//!
//! Chromium publica una sola sesión multimedia para todas sus pestañas: con
//! dos vídeos, al pausar uno puede seguir anunciando ese aunque el otro suene.
//! Su barra de pestañas sí dice cuál suena ("... - Audio playing"), y se lee
//! por UI Automation, como un lector de pantalla. Por ahí también se pulsa el
//! botón de pausa de `YouTube`, que Chromium solo expone si la pestaña está a la
//! vista en su ventana.
//!
//! Son llamadas a otro proceso: siempre en un hilo aparte, nunca en el del
//! mezclador.

use std::path::Path;

use windows::core::{w, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, TreeScope_Descendants,
    UIA_ButtonControlTypeId, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
    UIA_InvokePatternId, UIA_NamePropertyId, UIA_TabItemControlTypeId, UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId, IsWindowVisible};

/// Lo que añade Chromium al nombre de una pestaña que suena (inglés, español
/// de España y de Latinoamérica).
const AUDIBLE: [&str; 3] = [" - Audio playing", ": reproducción de audio", ": Reproducción de audio"];

/// Sitios que se quitan del final del título y salen como artista.
const SITES: [(&str, &str); 2] = [(" - YouTube Music", "YouTube Music"), (" - YouTube", "YouTube")];

/// Clase del botón de reproducir y pausar de `YouTube`.
const PLAY_BUTTON: &str = "ytp-play-button";

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Tab {
    /// Título de la página tal cual, para volver a encontrarla.
    page: String,
    pub title: String,
    pub site: &'static str,
    pub playing: bool,
    /// Se puede pausar y reanudar.
    pub can_toggle: bool,
}

/// El ejecutable del navegador de una sesión multimedia, si es Chromium.
pub fn browser_exe(aumid: &str) -> Option<&'static str> {
    let id = aumid.to_lowercase();
    if id.starts_with("msedgewebview2") {
        return None;
    }
    [("brave", "brave.exe"), ("chrome", "chrome.exe"), ("msedge", "msedge.exe"), ("vivaldi", "vivaldi.exe")]
        .into_iter()
        .find(|(p, _)| id.starts_with(p))
        .map(|(_, exe)| exe)
}

/// El título de la página si la pestaña con este nombre suena.
fn audible_page(tab: &str) -> Option<&str> {
    AUDIBLE.iter().find_map(|m| tab.rfind(m)).map(|i| &tab[..i])
}

/// Sin el contador del principio ni el sitio del final: título y sitio.
fn split_page(page: &str) -> (&str, &'static str) {
    let title = page
        .strip_prefix('(')
        .and_then(|r| r.split_once(") "))
        .filter(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit() || c == '+'))
        .map_or(page, |(_, rest)| rest);
    SITES.iter().find_map(|(end, site)| title.strip_suffix(end).map(|t| (t, *site))).unwrap_or((title, ""))
}

/// Si el vídeo suena, por el nombre de su botón ("Pausa (k)" si suena). `None`
/// en otro idioma. Más de fiar que la marca de audio de la pestaña, que sigue
/// puesta varios segundos tras pausar.
fn button_playing(name: &str) -> Option<bool> {
    let n = name.to_lowercase();
    if n.starts_with("pausa") || n.starts_with("pause") {
        Some(true)
    } else if ["play", "reproducir", "replay", "volver a"].iter().any(|p| n.starts_with(p)) {
        Some(false)
    } else {
        None
    }
}

/// Qué página enseñar, y si suena, con los nombres de las pestañas. `paused`:
/// título de la sesión en pausa que da Windows (la marca de audio tarda un par
/// de segundos en irse). `keep`: la que ya se enseñaba, que sigue aunque se
/// pause.
fn choose<'a>(tabs: &'a [String], paused: &str, keep: Option<&'a str>) -> Option<(&'a str, bool)> {
    let sounding = || tabs.iter().filter_map(|t| audible_page(t)).filter(|p| split_page(p).0.trim() != paused.trim());
    if let Some(k) = keep {
        if sounding().any(|p| p == k) {
            return Some((k, true));
        }
    }
    sounding()
        .next()
        .map(|p| (p, true))
        .or_else(|| keep.filter(|k| tabs.iter().any(|t| t.starts_with(k))).map(|k| (k, false)))
}

/// COM en este hilo mientras viva.
struct Com;

impl Com {
    fn new() -> Option<Self> {
        // SAFETY: se equilibra en `drop`, en el mismo hilo.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok().then_some(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: equilibra el `CoInitializeEx` de `new`.
        unsafe { CoUninitialize() };
    }
}

/// Busca en el navegador `exe` la pestaña que suena (ver `choose`).
pub fn scan(exe: &str, paused: &str, keep: Option<&Tab>) -> Option<Tab> {
    let _com = Com::new()?;
    // SAFETY: COM iniciado en este hilo hasta después de soltarlo todo.
    unsafe {
        let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let windows: Vec<IUIAutomationElement> =
            browser_windows(exe).into_iter().filter_map(|h| ui.ElementFromHandle(h).ok()).collect();
        let tabs: Vec<String> = windows
            .iter()
            .filter_map(|w| find_all(&ui, w, UIA_TabItemControlTypeId).ok())
            .flatten()
            .filter_map(|t| t.CachedName().ok().map(|n| n.to_string()))
            .collect();
        let (page, playing) = choose(&tabs, paused, keep.map(|k| k.page.as_str()))?;
        let button = play_button(&ui, &windows, page);
        let can_toggle = button.is_some();
        let playing =
            button.and_then(|b| b.CachedName().ok()).and_then(|n| button_playing(&n.to_string())).unwrap_or(playing);
        // En pausa solo se queda la que ya se enseñaba, para poder reanudarla.
        let resumable = can_toggle && keep.is_some_and(|k| k.page == page);
        if !playing && !resumable {
            return None;
        }
        let (title, site) = split_page(page);
        Some(Tab { page: page.to_owned(), title: title.to_owned(), site, playing, can_toggle })
    }
}

/// Pulsa el botón de reproducir y pausar de la pestaña.
pub fn toggle(exe: &str, tab: &Tab) -> bool {
    let Some(_com) = Com::new() else { return false };
    // SAFETY: COM iniciado en este hilo hasta después de soltarlo todo.
    unsafe {
        let Ok(ui) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) else {
            return false;
        };
        let windows: Vec<IUIAutomationElement> =
            browser_windows(exe).into_iter().filter_map(|h| ui.ElementFromHandle(h).ok()).collect();
        play_button(&ui, &windows, &tab.page)
            .and_then(|b| b.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).ok())
            .is_some_and(|p| p.Invoke().is_ok())
    }
}

/// Las ventanas visibles del navegador.
unsafe fn browser_windows(exe: &str) -> Vec<HWND> {
    let mut out = Vec::new();
    let mut last = None;
    // Tope por si la lista de ventanas cambia mientras se recorre.
    for _ in 0..500 {
        let Ok(h) = FindWindowExW(None, last, w!("Chrome_WidgetWin_1"), None) else { break };
        last = Some(h);
        if !IsWindowVisible(h).as_bool() {
            continue;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&raw mut pid));
        if crate::mixer_audio::exe_path(pid).is_some_and(|p| is_exe(&p, exe)) {
            out.push(h);
        }
    }
    out
}

pub fn is_exe(path: &Path, exe: &str) -> bool {
    path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(exe))
}

/// Los descendientes de un tipo, con nombre y clase ya leídos.
unsafe fn find_all(
    ui: &IUIAutomation,
    root: &IUIAutomationElement,
    kind: UIA_CONTROLTYPE_ID,
) -> Result<Vec<IUIAutomationElement>> {
    let cond = ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind.0))?;
    let cache = ui.CreateCacheRequest()?;
    cache.AddProperty(UIA_NamePropertyId)?;
    cache.AddProperty(UIA_ClassNamePropertyId)?;
    let list = root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache)?;
    Ok((0..list.Length()?).filter_map(|i| list.GetElement(i).ok()).collect())
}

/// El botón de la página `page`, si está a la vista en alguna ventana.
unsafe fn play_button(
    ui: &IUIAutomation,
    windows: &[IUIAutomationElement],
    page: &str,
) -> Option<IUIAutomationElement> {
    let doc = windows
        .iter()
        .filter_map(|w| find_all(ui, w, UIA_DocumentControlTypeId).ok())
        .flatten()
        .find(|d| d.CachedName().is_ok_and(|n| n == page))?;
    find_all(ui, &doc, UIA_ButtonControlTypeId)
        .ok()?
        .into_iter()
        .find(|b| b.CachedClassName().is_ok_and(|c| c.to_string().split(' ').any(|c| c == PLAY_BUTTON)))
}

#[cfg(test)]
mod tests {
    use super::{browser_exe, button_playing, choose, scan, split_page, toggle};

    const SONG: &str = "(105) Nightcore - Stitches (Lyrics) - YouTube";

    fn tabs(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn finds_the_other_video_that_sounds() {
        let t = tabs(&[
            "(105) El terrible \"delito\" - YouTube - Memory usage - 490 MB",
            "(105) Nightcore - Stitches (Lyrics) - YouTube - Audio playing - Memory usage - 367 MB",
        ]);
        assert_eq!(choose(&t, "El terrible \"delito\"", None), Some((SONG, true)));
        assert_eq!(split_page(SONG), ("Nightcore - Stitches (Lyrics)", "YouTube"));
    }

    #[test]
    fn reads_the_spanish_labels() {
        for mark in [": reproducción de audio", ": Reproducción de audio"] {
            let t = tabs(&[&format!("{SONG}{mark}")]);
            assert_eq!(choose(&t, "Otro", None), Some((SONG, true)));
        }
    }

    #[test]
    fn the_paused_video_is_not_the_other_one() {
        // Recién pausado: su pestaña aún lleva la marca.
        let t = tabs(&[&format!("{SONG} - Audio playing")]);
        assert_eq!(choose(&t, "Nightcore - Stitches (Lyrics)", None), None);
    }

    #[test]
    fn a_tab_paused_from_here_stays_until_another_sounds() {
        let quiet = tabs(&[SONG]);
        assert_eq!(choose(&quiet, "Otro", None), None);
        assert_eq!(choose(&quiet, "Otro", Some(SONG)), Some((SONG, false)));
        let other = tabs(&[SONG, "Radio - Audio playing"]);
        assert_eq!(choose(&other, "Otro", Some(SONG)), Some(("Radio", true)));
        // Cerrada: se va.
        assert_eq!(choose(&[], "Otro", Some(SONG)), None);
    }

    #[test]
    fn the_button_says_if_it_plays() {
        assert_eq!(button_playing("Pausa (k)"), Some(true));
        assert_eq!(button_playing("Pause keyboard shortcut k"), Some(true));
        assert_eq!(button_playing("Reproducir combinación de teclas k"), Some(false));
        assert_eq!(button_playing("Play (k)"), Some(false));
        assert_eq!(button_playing("Lecture (k)"), None);
    }

    #[test]
    fn titles_that_only_look_like_a_counter() {
        assert_eq!(split_page("(Live) Song - YouTube"), ("(Live) Song", "YouTube"));
        assert_eq!(split_page("Radio en directo"), ("Radio en directo", ""));
    }

    #[test]
    fn only_chromium_browsers() {
        assert_eq!(browser_exe("Brave"), Some("brave.exe"));
        assert_eq!(browser_exe("Chrome.UserData.Profile1"), Some("chrome.exe"));
        assert_eq!(browser_exe("MSEdge"), Some("msedge.exe"));
        assert_eq!(browser_exe("msedgewebview2.exe"), None);
        assert_eq!(browser_exe("Spotify.exe"), None);
    }

    /// Lee la pestaña que suena en Brave; con `RG_TAB_TOGGLE` la pausa y la
    /// reanuda.
    #[test]
    #[ignore = "lee (y puede pausar) las pestañas reales del equipo"]
    fn real_tab() {
        let at = std::time::Instant::now();
        let tab = scan("brave.exe", "", None);
        println!("{tab:?} en {:?}", at.elapsed());
        let Some(tab) = tab.filter(|t| t.can_toggle && std::env::var_os("RG_TAB_TOGGLE").is_some()) else { return };
        assert!(toggle("brave.exe", &tab));
        std::thread::sleep(std::time::Duration::from_secs(1));
        let paused = scan("brave.exe", "", Some(&tab));
        println!("tras pausar: {paused:?}");
        assert!(toggle("brave.exe", &tab));
        std::thread::sleep(std::time::Duration::from_secs(1));
        let resumed = scan("brave.exe", "", Some(&tab));
        println!("tras reanudar: {resumed:?}");
        assert!(paused.is_some_and(|t| !t.playing) && resumed.is_some_and(|t| t.playing));
    }
}
