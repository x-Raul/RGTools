//! Dónde caben las pastillas en la barra de tareas sin pisar sus iconos.
//!
//! Windows no dice hasta dónde llegan los iconos: las ventanas clásicas de la
//! barra siguen ahí, pero con medidas viejas. Los botones de verdad se leen por
//! UI Automation, en otro hilo (es otra llamada al Explorador, que puede
//! tardar), y solo cuando cambia algo que se mira gratis o cada `STALE`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId,
    UIA_ClassNamePropertyId, UIA_ControlTypePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowRect, PostMessageW, WM_APP};

/// Los iconos se han movido: hay que volver a colocar las pastillas.
pub(super) const WM_DOCK: u32 = WM_APP + 1;
/// Aunque nada parezca cambiar, se vuelve a mirar.
const STALE: Duration = Duration::from_secs(10);

/// De dónde a dónde van los botones de la barra (píxeles de pantalla).
type Icons = (i32, i32);

/// Lo último que se leyó.
struct Seen {
    icons: Option<Icons>,
    at: Instant,
    /// Lo que se mira gratis: si cambia, se vuelve a leer.
    hint: [i32; 4],
    /// La última lectura cambió algo: puede que aún se estén moviendo.
    moving: bool,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);

/// Los botones de la barra según la última lectura; pide otra si hace falta,
/// que avisa a `notify` con `WM_DOCK` si algo cambió.
pub(super) fn icons(taskbar: HWND, tray: i32, notify: HWND) -> Option<Icons> {
    let hint = hint(taskbar, tray);
    let (icons, fresh) = crate::lock::lock(&SEEN)
        .as_ref()
        .map_or((None, false), |s| (s.icons, s.hint == hint && !s.moving && s.at.elapsed() < STALE));
    if !fresh && !BUSY.swap(true, Ordering::AcqRel) {
        let (bar, to) = (taskbar.0 as isize, notify.0 as isize);
        let spawned = std::thread::Builder::new().name("rg-dock".into()).spawn(move || {
            let now = read(HWND(bar as _), tray);
            let changed = {
                let mut seen = crate::lock::lock(&SEEN);
                let changed = seen.as_ref().is_none_or(|s| s.icons != now);
                *seen = Some(Seen { icons: now, at: Instant::now(), hint, moving: changed });
                changed
            };
            BUSY.store(false, Ordering::Release);
            if changed {
                // SAFETY: sin punteros; si la ventana ya no existe solo falla.
                let _ = unsafe { PostMessageW(Some(HWND(to as _)), WM_DOCK, WPARAM(0), LPARAM(0)) };
            }
        });
        if spawned.is_err() {
            BUSY.store(false, Ordering::Release);
        }
    }
    icons
}

/// Las ventanas clásicas de la barra: no dicen dónde acaban los iconos, pero
/// se mueven con ellos.
fn hint(taskbar: HWND, tray: i32) -> [i32; 4] {
    let mut out = [tray, 0, 0, 0];
    for (i, class) in [w!("Start"), w!("ReBarWindow32")].into_iter().enumerate() {
        let mut r = RECT::default();
        // SAFETY: `r` es local y las clases son constantes.
        unsafe {
            if let Ok(h) = FindWindowExW(Some(taskbar), None, class, None) {
                let _ = GetWindowRect(h, &raw mut r);
            }
        }
        out[i + 1] = r.left;
        out[3] += r.right;
    }
    out
}

fn read(taskbar: HWND, tray: i32) -> Option<Icons> {
    // SAFETY: COM se inicia y se cierra en este hilo, con todo lo suyo ya
    // soltado al volver de `buttons`.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let all = buttons(taskbar);
        CoUninitialize();
        span(&all.ok()?, tray)
    }
}

/// Clase, borde izquierdo y derecho de cada botón de la barra.
unsafe fn buttons(taskbar: HWND) -> windows::core::Result<Vec<(String, i32, i32)>> {
    let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
    let cond = ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_ButtonControlTypeId.0))?;
    let cache = ui.CreateCacheRequest()?;
    cache.AddProperty(UIA_ClassNamePropertyId)?;
    cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
    let list = ui.ElementFromHandle(taskbar)?.FindAllBuildCache(TreeScope_Descendants, &cond, &cache)?;
    let mut out = Vec::new();
    for i in 0..list.Length()? {
        let b = list.GetElement(i)?;
        let r = b.CachedBoundingRectangle()?;
        out.push((b.CachedClassName()?.to_string(), r.left, r.right));
    }
    Ok(out)
}

/// Lo que ocupan Inicio, la búsqueda y las apps, sin la bandeja ni el tiempo
/// (que tiene su sitio aparte, a la izquierda del todo).
fn span(all: &[(String, i32, i32)], tray: i32) -> Option<Icons> {
    let start = all.iter().find(|b| !b.0.starts_with("SystemTray.") && b.0 == "ToggleButton").map_or(i32::MIN, |b| b.1);
    let mut icons = all.iter().filter(|(class, l, r)| !class.starts_with("SystemTray.") && l < r && *l >= start && *l < tray);
    let first = icons.next()?;
    Some(icons.fold((first.1, first.2), |(l, r), b| (l.min(b.1), r.max(b.2))))
}

/// Reparte pastillas de anchos `w`, en orden, entre el hueco de la derecha y el
/// de la izquierda. Devuelve cuántas van a la izquierda y cuántas detrás de
/// esas a la derecha; si no caben todas, sobran las últimas.
///
/// A la derecha van todas las que quepan (su sitio de siempre), empezando por
/// la última; las primeras pasan a la izquierda.
pub(super) fn split(w: &[f32], gap: f32, left: f32, right: f32) -> (usize, usize) {
    let fit = |it: &mut dyn Iterator<Item = &f32>, room: f32| {
        let mut used = -gap;
        it.take_while(|w| {
            used += gap + **w;
            used <= room
        })
        .count()
    };
    // Se quitan de derecha a izquierda hasta que quepan todas las que quedan.
    (0..=w.len())
        .rev()
        .find_map(|n| {
            let r = fit(&mut w[..n].iter().rev(), right);
            let l = fit(&mut w[..n - r].iter(), left);
            (l + r == n).then_some((l, r))
        })
        .unwrap_or((0, 0))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const ALL: [f32; 4] = [132.0, 134.0, 34.0, 128.0];

    #[test]
    fn pills_go_right_and_the_ones_left_over_to_the_left() {
        assert_eq!(split(&ALL, 6.0, 300.0, 1000.0), (0, 4));
        // Justas: 428 y tres huecos de 6.
        assert_eq!(split(&ALL, 6.0, 300.0, 446.0), (0, 4));
        assert_eq!(split(&ALL, 6.0, 300.0, 445.0), (1, 3));
        assert_eq!(split(&ALL, 6.0, 300.0, 200.0), (2, 2));
        // Sin sitio a la derecha: las que quepan a la izquierda.
        assert_eq!(split(&ALL, 6.0, 300.0, -20.0), (2, 0));
        // Sin sitio para todas: se esconden de derecha a izquierda (disco, otros
        // discos, RAM, CPU), aunque la última cupiera sola.
        assert_eq!(split(&ALL, 6.0, 140.0, 180.0), (1, 2));
        assert_eq!(split(&ALL, 6.0, 140.0, 140.0), (1, 1));
        assert_eq!(split(&ALL, 6.0, 140.0, 130.0), (1, 0));
        assert_eq!(split(&ALL, 6.0, 0.0, 132.0), (0, 1));
        assert_eq!(split(&ALL, 6.0, -5.0, 0.0), (0, 0));
        assert_eq!(split(&[], 6.0, 100.0, 100.0), (0, 0));
    }

    #[test]
    fn icons_leave_out_the_tray_and_the_weather() {
        let b = |c: &str, l, r| (c.to_owned(), l, r);
        let all = [
            b("Taskbar.WidgetsButton", 8, 160),
            b("ToggleButton", 650, 695),
            b("ToggleButton", 697, 917),
            b("Taskbar.TaskListButtonAutomationPeer", 919, 963),
            b("Taskbar.TaskListButtonAutomationPeer", 1227, 1271),
            // Escondido en el menú de más: sin medidas.
            b("Taskbar.TaskListButtonAutomationPeer", 0, 0),
            b("SystemTray.NormalButton", 1646, 1678),
        ];
        assert_eq!(span(&all, 1646), Some((650, 1271)));
        assert_eq!(span(&all[6..], 1646), None);
    }

    /// Dónde están ahora los iconos de verdad y cuánto cuesta saberlo.
    #[test]
    #[ignore = "lee la barra de tareas real"]
    fn real_icons() {
        // SAFETY: lectura de ventanas del sistema.
        let tb = unsafe { super::super::taskbar() }.unwrap();
        // SAFETY: lo mismo.
        let tray = unsafe { super::super::tray_left(&tb) };
        for _ in 0..3 {
            let at = Instant::now();
            let icons = read(tb.hwnd, tray);
            println!("{icons:?}, bandeja en {tray}, en {:?}", at.elapsed());
        }
    }
}
