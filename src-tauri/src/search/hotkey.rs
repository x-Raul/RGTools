//! Ctrl+Espacio, el único atajo global. Con un juego (o un vídeo) a pantalla
//! completa delante se suelta: mientras está registrado, Windows se queda la
//! combinación y el juego no la ve, así que no basta con no hacerle caso.
//!
//! Se mira al cambiar la ventana de delante (un aviso de Windows, sin gastar
//! nada) y otra vez un momento después, porque muchos juegos pasan a pantalla
//! completa ya abiertos. Solo mientras está suelto se repasa cada poco, para
//! recuperarlo si esa misma ventana deja la pantalla completa.
//!
//! Sobre `unsafe`: user32, siempre desde el hilo `rg-search`.

use std::sync::atomic::Ordering;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_CONTROL, MOD_NOREPEAT, VK_SPACE};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_NEW, ABM_REMOVE, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, IsZoomed, KillTimer,
    PostMessageW, SetTimer, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, GWL_STYLE, WINEVENT_OUTOFCONTEXT, WS_CAPTION, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

use super::ui::{HWND_SEARCH, T_HOTKEY, WM_FOREGROUND, WM_SHELL};

const HOTKEY_ID: i32 = 0x5247; // "RG"
const RECHECK_MS: u32 = 1500;

pub struct Hotkey {
    hwnd: HWND,
    on: bool,
}

impl Hotkey {
    /// `None` si la combinación ya es de otra app.
    pub unsafe fn new(hwnd: HWND) -> Option<Self> {
        let mut k = Self { hwnd, on: false };
        k.set(true);
        k.on.then_some(k)
    }

    /// Para probar junto a la app instalada, que es quien tiene el atajo.
    #[cfg(debug_assertions)]
    pub fn none(hwnd: HWND) -> Self {
        Self { hwnd, on: false }
    }

    /// Avisa a la ventana (`WM_FOREGROUND`) de cada cambio de ventana activa.
    pub unsafe fn watch(&self) {
        // Vive lo que el hilo: Windows lo quita al terminar.
        let _ = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        // Por si al arrancar ya hay un juego delante.
        let _ = PostMessageW(Some(self.hwnd), WM_FOREGROUND, WPARAM(0), LPARAM(0));
    }

    unsafe fn set(&mut self, on: bool) {
        if on == self.on {
            return;
        }
        if on {
            self.on = RegisterHotKey(Some(self.hwnd), HOTKEY_ID, MOD_CONTROL | MOD_NOREPEAT, u32::from(VK_SPACE.0)).is_ok();
        } else {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID);
            self.on = false;
        }
    }

    /// Cambió la ventana de delante: se mira ya y otra vez en un momento.
    pub unsafe fn foreground_changed(&mut self) {
        self.set(!fullscreen());
        SetTimer(Some(self.hwnd), T_HOTKEY, RECHECK_MS, None);
    }

    /// `T_HOTKEY`: sigue mirando solo mientras el atajo está suelto.
    pub unsafe fn recheck(&mut self) {
        self.set(!fullscreen());
        if self.on {
            let _ = KillTimer(Some(self.hwnd), T_HOTKEY);
        }
    }

    /// Otra vuelta de `T_HOTKEY`, aunque el atajo ya esté puesto.
    pub unsafe fn look_again(&self) {
        SetTimer(Some(self.hwnd), T_HOTKEY, RECHECK_MS, None);
    }

    /// Se pulsó. `false` si la ventana de delante pasó a pantalla completa sin
    /// avisar: esta pulsación no abre nada y las siguientes ya son del juego.
    pub unsafe fn pressed(&mut self) -> bool {
        if fullscreen() {
            self.foreground_changed();
            return false;
        }
        true
    }
}

/// Que Windows avise (`WM_SHELL`) cuando algo pasa a pantalla completa o sale,
/// aunque la ventana de delante sea la misma (F11, un vídeo). Es el aviso de
/// las barras del escritorio; sin pedir sitio, no aparta a nadie.
pub unsafe fn watch_fullscreen(hwnd: HWND, on: bool) {
    let mut bar = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: WM_SHELL,
        ..Default::default()
    };
    SHAppBarMessage(if on { ABM_NEW } else { ABM_REMOVE }, &raw mut bar);
}

/// Con la barra de tareas oculta automáticamente, una ventana maximizada
/// normal también tapa el monitor entero: esa no cuenta.
pub unsafe fn fullscreen() -> bool {
    let fg = GetForegroundWindow();
    let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
    let maximized = IsZoomed(fg).as_bool() && style & WS_CAPTION.0 == WS_CAPTION.0;
    !maximized && crate::screen::fullscreen()
}

/// Como `fullscreen`, pero para no enseñar nada encima: también cuenta lo que
/// ocupa el monitor de `at` sin ser la ventana activa (un vídeo a pantalla
/// completa mientras se usa otra ventana).
pub unsafe fn covered(at: POINT) -> bool {
    if fullscreen() {
        return true;
    }
    let mon = MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(mon, &raw mut mi).as_bool() {
        return false;
    }
    let mut look = (mi.rcMonitor, mon, false);
    // Devuelve error si se corta antes del final: es lo normal.
    let _ = EnumWindows(Some(covers), LPARAM(&raw mut look as isize));
    look.2
}

/// De delante atrás: la primera ventana que llene el monitor decide.
unsafe extern "system" fn covers(h: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `covered` pasa su variable, viva mientras dura `EnumWindows`.
    let (mon, handle, found) = &mut *(lp.0 as *mut (RECT, HMONITOR, bool));
    let (style, ex) = (GetWindowLongPtrW(h, GWL_STYLE) as u32, GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
    // Las capas de los juegos y del sistema (se atraviesan o no se activan) no
    // son lo que se está viendo.
    let mut buf = [0u16; 64];
    let n = GetClassNameW(h, &mut buf).max(0) as usize;
    let class = String::from_utf16_lossy(&buf[..n]);
    let layer = ex & (WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0 != 0 || crate::screen::switcher(&class);
    if layer || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || hidden(h) {
        return true.into();
    }
    if IsZoomed(h).as_bool() && style & WS_CAPTION.0 == WS_CAPTION.0 {
        // Maximizada normal: tapa lo que haya detrás en su monitor.
        return (MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) != *handle).into();
    }
    let mut r = RECT::default();
    let fills = GetWindowRect(h, &raw mut r).is_ok()
        && r.left <= mon.left
        && r.top <= mon.top
        && r.right >= mon.right
        && r.bottom >= mon.bottom;
    *found = fills && !crate::screen::desktop(&class);
    (!fills).into()
}

/// Windows la da por visible, pero no se ve (otro escritorio, apps suspendidas).
unsafe fn hidden(h: HWND) -> bool {
    let mut cloaked = 0u32;
    let size = std::mem::size_of::<u32>() as u32;
    DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size).is_ok() && cloaked != 0
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let h = HWND_SEARCH.load(Ordering::Acquire);
    if h != 0 {
        let _ = PostMessageW(Some(HWND(h as _)), WM_FOREGROUND, WPARAM(0), LPARAM(0));
    }
}
