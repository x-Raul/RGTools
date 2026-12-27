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

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_CONTROL, MOD_NOREPEAT, VK_SPACE};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowLongPtrW, IsZoomed, KillTimer, PostMessageW, SetTimer, EVENT_SYSTEM_FOREGROUND, GWL_STYLE,
    WINEVENT_OUTOFCONTEXT, WS_CAPTION,
};

use super::ui::{HWND_SEARCH, T_HOTKEY, WM_FOREGROUND};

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

/// Con la barra de tareas oculta automáticamente, una ventana maximizada
/// normal también tapa el monitor entero: esa no cuenta.
unsafe fn fullscreen() -> bool {
    let fg = GetForegroundWindow();
    let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
    let maximized = IsZoomed(fg).as_bool() && style & WS_CAPTION.0 == WS_CAPTION.0;
    !maximized && crate::screen::fullscreen()
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let h = HWND_SEARCH.load(Ordering::Acquire);
    if h != 0 {
        let _ = PostMessageW(Some(HWND(h as _)), WM_FOREGROUND, WPARAM(0), LPARAM(0));
    }
}
