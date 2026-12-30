//! El compás de las animaciones del notch: un aviso (`WM_BEAT`) por cada
//! fotograma de la pantalla.
//!
//! Los temporizadores de Windows van de 15,6 en 15,6 ms y no saben cuándo pinta
//! la pantalla: unos fotogramas salían dos veces y otros ninguno. Aquí un hilo
//! espera a cada refresco (`DwmFlush`), solo mientras algo se mueve.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::ui::WM_BEAT;

/// La animación en marcha; al cambiar, el hilo de la anterior acaba.
static TURN: AtomicU32 = AtomicU32::new(0);
/// Hay un fotograma pedido y sin pintar: no se acumulan.
static OWED: AtomicBool = AtomicBool::new(false);

/// Empieza a avisar a `hwnd`. `false` si no se pudo crear el hilo.
pub fn start(hwnd: HWND) -> bool {
    let turn = TURN.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    OWED.store(false, Ordering::Release);
    let to = hwnd.0 as isize;
    let run = move || {
        while TURN.load(Ordering::Acquire) == turn {
            let at = Instant::now();
            // SAFETY: sin parámetros.
            let ok = unsafe { DwmFlush() }.is_ok();
            // Con la pantalla apagada puede fallar o volver al momento.
            if !ok || at.elapsed() < Duration::from_millis(1) {
                std::thread::sleep(Duration::from_millis(4));
            }
            if TURN.load(Ordering::Acquire) == turn && !OWED.swap(true, Ordering::AcqRel) {
                // SAFETY: sin punteros; si la ventana ya no existe solo falla.
                let _ = unsafe { PostMessageW(Some(HWND(to as _)), WM_BEAT, WPARAM(0), LPARAM(0)) };
            }
        }
    };
    std::thread::Builder::new().name("rg-beat".into()).spawn(run).is_ok()
}

pub fn stop() {
    TURN.fetch_add(1, Ordering::AcqRel);
}

/// El fotograma pedido ya está en pantalla.
pub fn done() {
    OWED.store(false, Ordering::Release);
}
