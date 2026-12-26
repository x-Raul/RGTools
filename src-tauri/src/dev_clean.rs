//! Limpieza de desarrollo, en la pastilla de RAM: cierra los `node`, `python` y
//! parecidos que se quedan abiertos. El clic derecho abre un menú para elegir
//! qué grupo; el doble clic cierra los dos.
//!
//! Van en dos grupos, según quién los abrió: los de una terminal (o sueltos,
//! con quien los abrió ya cerrado) y los que mantienen Claude o un editor
//! (servidores MCP, de lenguaje...), que solo se cierran si se pide. Los que
//! trae otra app (los `node.exe` de Adobe, un servicio...) no se tocan.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, LPARAM, UNICODE_STRING, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Lo que se limpia (sin `.exe`).
const RUNTIMES: [&str; 11] =
    ["node", "python", "python3", "pythonw", "py", "bun", "deno", "uv", "uvx", "esbuild", "php"];
/// Programas que mantienen sus propios servidores.
const TOOLS: [&str; 15] = [
    "claude", "codex", "gemini", "code", "code - insiders", "cursor", "windsurf", "antigravity", "zed", "devenv",
    "idea64", "pycharm64", "webstorm64", "rider64", "sublime_text",
];
/// Los que también pueden ser un `node.exe`: por su línea de comandos.
const TOOL_SCRIPTS: [&str; 3] = ["claude-code", "@openai\\codex", "gemini-cli"];
/// Consolas donde se escribe: lo que cuelga de una lo abrió alguien, aunque
/// esté dentro de un editor. `cmd` no: los editores lo usan de lanzadera.
const CONSOLES: [&str; 5] = ["powershell", "pwsh", "bash", "sh", "zsh"];
/// Otras formas de abrir algo desde una terminal.
const TERMINALS: [&str; 7] =
    ["cmd", "windowsterminal", "wt", "openconsole", "mintty", "alacritty", "wezterm-gui"];

#[derive(Clone, Debug, Default)]
struct Proc {
    parent: u32,
    /// En minúsculas y sin `.exe`.
    name: String,
    /// Cuándo empezó: con el PID, lo identifica (Windows reutiliza los PID).
    born: u64,
    /// En minúsculas; solo de los `RUNTIMES`.
    command: String,
    bytes: u64,
}

impl Proc {
    fn is_tool(&self) -> bool {
        TOOLS.contains(&self.name.as_str()) || TOOL_SCRIPTS.iter().any(|s| self.command.contains(s))
    }
}

type Procs = HashMap<u32, Proc>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Group {
    Dev,
    /// De Claude o de un editor.
    Tools,
}

/// Quién abrió `pid`, si sigue vivo (un PID reutilizado nació después).
fn parent(pid: u32, all: &Procs) -> Option<(u32, &Proc)> {
    let me = all.get(&pid)?;
    let p = all.get(&me.parent).filter(|p| me.parent != pid && p.born != 0 && p.born <= me.born)?;
    Some((me.parent, p))
}

/// En qué grupo va `pid`; `None` si no se toca.
fn group(pid: u32, all: &Procs) -> Option<Group> {
    let me = all.get(&pid)?;
    if !RUNTIMES.contains(&me.name.as_str()) || me.is_tool() {
        return None;
    }
    let (mut at, mut top, mut console) = (pid, me, false);
    // Tope de saltos, por si hubiera un ciclo.
    for _ in 0..32 {
        let Some((id, p)) = parent(at, all).filter(|(_, p)| p.name != "explorer") else { break };
        if p.is_tool() {
            return Some(if console { Group::Dev } else { Group::Tools });
        }
        console |= CONSOLES.contains(&p.name.as_str());
        (at, top) = (id, p);
    }
    // El de más arriba dice de quién es: una terminal, o de otra app.
    let n = top.name.as_str();
    (RUNTIMES.contains(&n) || CONSOLES.contains(&n) || TERMINALS.contains(&n)).then_some(Group::Dev)
}

/// Lo que se cerraría de un grupo.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct Batch {
    /// (PID, cuándo empezó).
    pids: Vec<(u32, u64)>,
    bytes: u64,
    /// Cuántos hay de cada uno, de más a menos.
    names: Vec<(String, usize)>,
}

impl Batch {
    fn of(which: Group, all: &Procs, me: u32) -> Self {
        // Nunca lo que abrió esta app (al probarla con `tauri dev`).
        let mut mine = HashSet::from([me]);
        let mut at = me;
        while let Some((id, _)) = parent(at, all) {
            if !mine.insert(id) {
                break;
            }
            at = id;
        }
        let mut out = Self::default();
        for (&pid, p) in all {
            if mine.contains(&pid) || p.born == 0 || group(pid, all) != Some(which) {
                continue;
            }
            out.pids.push((pid, p.born));
            out.bytes += p.bytes;
            match out.names.iter_mut().find(|(n, _)| *n == p.name) {
                Some((_, n)) => *n += 1,
                None => out.names.push((p.name.clone(), 1)),
            }
        }
        out.names.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// "3 · 240 MB".
    fn amount(&self) -> String {
        let mb = self.bytes >> 20;
        let size = if mb < 1000 { format!("{mb} MB") } else { format!("{:.1} GB", mb as f64 / 1024.0) };
        format!("{} \u{b7} {size}", self.pids.len())
    }

    /// "node ×2, python ×1".
    fn list(&self) -> String {
        self.names.iter().map(|(n, c)| format!("{n} \u{d7}{c}")).collect::<Vec<_>>().join(", ")
    }

    /// Los cierra. Devuelve cuántos.
    fn close(&self) -> usize {
        self.pids.iter().filter(|(pid, born)| close(*pid, *born)).count()
    }
}

/// Un proceso abierto; se cierra el identificador al soltarlo.
struct Open(HANDLE);

impl Open {
    fn new(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Option<Self> {
        // SAFETY: sin punteros; el identificador se cierra en `drop`.
        unsafe { OpenProcess(access, false, pid) }.ok().map(Self)
    }

    fn born(&self) -> Option<u64> {
        let mut t = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut t;
        // SAFETY: cuatro variables locales y un proceso abierto.
        unsafe { GetProcessTimes(self.0, created, exited, kernel, user) }.ok()?;
        Some(u64::from(t[0].dwHighDateTime) << 32 | u64::from(t[0].dwLowDateTime))
    }

    fn bytes(&self) -> u64 {
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut m = PROCESS_MEMORY_COUNTERS { cb: size, ..Default::default() };
        // SAFETY: `m` es local y `size` es su tamaño real.
        let ok = unsafe { GetProcessMemoryInfo(self.0, &raw mut m, size) }.is_ok();
        if ok { m.WorkingSetSize as u64 } else { 0 }
    }

    fn command(&self) -> Option<String> {
        // Una `UNICODE_STRING` y, detrás, su texto. En `u64`, para que quede
        // alineada; 64 KB es lo más que mide una línea de comandos.
        let mut buf = vec![0u64; (65536 + 64) / 8];
        let len = (buf.len() * 8) as u32;
        // SAFETY: `buf` mide `len` bytes. Si la llamada va bien, empieza por
        // una `UNICODE_STRING` cuyo texto está en el propio `buf`.
        unsafe {
            NtQueryInformationProcess(
                self.0,
                ProcessCommandLineInformation,
                buf.as_mut_ptr().cast(),
                len,
                std::ptr::null_mut(),
            )
            .ok()
            .ok()?;
            let s = &*buf.as_ptr().cast::<UNICODE_STRING>();
            if s.Buffer.is_null() {
                return None;
            }
            Some(String::from_utf16_lossy(std::slice::from_raw_parts(s.Buffer.0, usize::from(s.Length / 2))))
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: lo abrió `new` y no se ha cerrado.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Cierra `pid` si sigue siendo el que empezó en `born`.
fn close(pid: u32, born: u64) -> bool {
    Open::new(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE)
        .filter(|p| p.born() == Some(born))
        // SAFETY: el proceso está abierto con permiso para cerrarlo.
        .is_some_and(|p| unsafe { TerminateProcess(p.0, 1) }.is_ok())
}

/// Todos los procesos.
fn processes() -> Procs {
    let mut out = Procs::new();
    // SAFETY: `e` es local y `dwSize` dice su tamaño; la lista se cierra.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &raw mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase();
            let name = name.strip_suffix(".exe").unwrap_or(&name).to_owned();
            let mut p = Proc { parent: e.th32ParentProcessID, name, ..Proc::default() };
            if let Some(o) = Open::new(e.th32ProcessID, PROCESS_QUERY_LIMITED_INFORMATION) {
                p.born = o.born().unwrap_or(0);
                if RUNTIMES.contains(&p.name.as_str()) {
                    p.bytes = o.bytes();
                    p.command = o.command().unwrap_or_default().to_lowercase();
                }
            }
            out.insert(e.th32ProcessID, p);
            ok = Process32NextW(snap, &raw mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

const CLOSE_DEV: usize = 1;
const CLOSE_TOOLS: usize = 2;
const TASK_MANAGER: usize = 3;

/// El menú está abierto, o hay una limpieza en marcha.
static OPEN: AtomicBool = AtomicBool::new(false);

/// Abre el menú junto al ratón, en su propio hilo.
pub fn menu() {
    // SAFETY: `run` crea, usa y suelta la ventana y el menú en ese hilo.
    background(|| unsafe { run() });
}

/// Cierra los dos grupos sin preguntar.
pub fn close_all() {
    background(|| {
        let all = processes();
        for g in [Group::Dev, Group::Tools] {
            report(&Batch::of(g, &all, std::process::id()));
        }
    });
}

/// `f` en otro hilo, si no hay ya algo en marcha.
fn background(f: impl FnOnce() + Send + 'static) {
    if OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("rg-clean".into()).spawn(move || {
        f();
        OPEN.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        OPEN.store(false, Ordering::Release);
    }
}

unsafe fn run() {
    let all = processes();
    let me = std::process::id();
    let (dev, tools) = (Batch::of(Group::Dev, &all, me), Batch::of(Group::Tools, &all, me));
    match ask(&dev, &tools) {
        CLOSE_DEV => report(&dev),
        CLOSE_TOOLS => report(&tools),
        TASK_MANAGER => {
            ShellExecuteW(None, w!("open"), w!("taskmgr.exe"), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        }
        _ => {}
    }
}

fn report(b: &Batch) {
    let closed = b.close();
    crate::log::line(&format!("clean: closed {closed} of {} ({})", b.pids.len(), b.list()));
}

/// Enseña el menú. Devuelve lo elegido (0 si nada).
unsafe fn ask(dev: &Batch, tools: &Batch) -> usize {
    // Un menú necesita una ventana del mismo hilo, y que esté delante, para
    // cerrarse al pulsar fuera.
    let Ok(owner) =
        CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, 0, 0, 0, 0, None, None, None, None)
    else {
        return 0;
    };
    let mut picked = 0;
    if let Ok(menu) = CreatePopupMenu() {
        let groups = [
            (dev, CLOSE_DEV, "Close dev processes", "No dev processes open"),
            (tools, CLOSE_TOOLS, "Close Claude and editor servers", ""),
        ];
        for (b, id, text, none) in groups {
            if b.pids.is_empty() {
                if !none.is_empty() {
                    let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(none));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                }
                continue;
            }
            let _ = AppendMenuW(menu, MF_STRING, id, &HSTRING::from(format!("{text}\t{}", b.amount())));
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(b.list()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        let _ = AppendMenuW(menu, MF_STRING, TASK_MANAGER, w!("Task Manager"));
        let mut at = windows::Win32::Foundation::POINT::default();
        let _ = GetCursorPos(&raw mut at);
        let _ = SetForegroundWindow(owner);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON;
        picked = TrackPopupMenu(menu, flags, at.x, at.y, None, owner, None).0 as usize;
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
    let _ = DestroyWindow(owner);
    picked
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// (pid, padre, nombre, línea de comandos); nacen en ese orden.
    fn procs(list: &[(u32, u32, &str, &str)]) -> Procs {
        (1..)
            .zip(list)
            .map(|(born, &(pid, parent, name, command))| {
                (pid, Proc { parent, name: name.into(), born, command: command.into(), bytes: 10 << 20 })
            })
            .collect()
    }

    #[test]
    fn what_a_terminal_or_nobody_keeps_is_dev() {
        let p = procs(&[
            (1, 0, "explorer", ""),
            (2, 1, "windowsterminal", ""),
            (3, 2, "powershell", ""),
            (4, 3, "node", "node vite"),
            (5, 4, "esbuild", ""),
            // Quien lo abrió ya no está.
            (6, 99, "python", ""),
            // Una orden instalada con pip, desde la terminal.
            (7, 3, "uvicorn", ""),
            (8, 7, "python", ""),
        ]);
        for pid in [4, 5, 6, 8] {
            assert_eq!(group(pid, &p), Some(Group::Dev), "{pid}");
        }
        for pid in [1, 2, 3, 7] {
            assert_eq!(group(pid, &p), None, "{pid}");
        }
    }

    #[test]
    fn servers_of_claude_and_editors_go_apart() {
        let p = procs(&[
            (1, 0, "explorer", ""),
            (2, 1, "claude", ""),
            (3, 2, "cmd", ""),
            (4, 3, "node", "node mcp"),
            (5, 2, "headroom", ""),
            (6, 5, "python", ""),
            // La terminal de dentro del editor: lo abrió alguien.
            (7, 1, "code", ""),
            (8, 7, "powershell", ""),
            (9, 8, "node", "node vite"),
            (10, 7, "node", "tsserver"),
            // Claude abierto desde una terminal, como `node`.
            (11, 8, "node", r"node c:\npm\@anthropic-ai\claude-code\cli.js"),
            (12, 11, "python", "mcp"),
        ]);
        for pid in [4, 6, 10, 12] {
            assert_eq!(group(pid, &p), Some(Group::Tools), "{pid}");
        }
        assert_eq!(group(9, &p), Some(Group::Dev));
        assert_eq!(group(11, &p), None);
    }

    #[test]
    fn what_other_apps_bring_is_left_alone() {
        let p = procs(&[
            (1, 0, "explorer", ""),
            (2, 1, "creative cloud", ""),
            (3, 2, "node", ""),
            (4, 0, "services", ""),
            (5, 4, "svchost", ""),
            (6, 5, "cmd", ""),
            (7, 6, "python", ""),
        ]);
        assert_eq!((group(3, &p), group(7, &p)), (None, None));
    }

    #[test]
    fn a_reused_pid_is_not_the_parent() {
        // 2 murió y otro programa heredó su número después de nacer 3.
        let p = procs(&[(3, 2, "node", ""), (2, 0, "creative cloud", "")]);
        assert_eq!(group(3, &p), Some(Group::Dev));
    }

    #[test]
    fn a_batch_leaves_out_what_opened_this_app() {
        let p = procs(&[
            (1, 0, "powershell", ""),
            (2, 1, "node", "tauri dev"),
            (3, 2, "musicrg", ""),
            (4, 1, "node", ""),
            (5, 1, "node", ""),
            (6, 1, "bun", ""),
        ]);
        let b = Batch::of(Group::Dev, &p, 3);
        assert!(!b.pids.iter().any(|(pid, _)| *pid == 2));
        assert_eq!((b.amount(), b.list()), ("3 \u{b7} 30 MB".into(), "node \u{d7}2, bun \u{d7}1".into()));
    }

    #[test]
    fn closes_only_the_process_it_saw() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let born = processes()[&pid].born;
        // Mismo PID, otro proceso: ni tocarlo.
        assert!(!close(pid, born + 1));
        assert!(child.try_wait().unwrap().is_none());
        assert!(close(pid, born));
        assert!(!child.wait().unwrap().success());
    }

    /// El recorrido entero con un `node` de verdad, cerrando solo ese.
    #[test]
    #[ignore = "necesita node instalado"]
    fn closes_a_real_node() {
        let mut child = std::process::Command::new("node").args(["-e", "setTimeout(()=>{},30000)"]).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut b = Batch::of(Group::Dev, &processes(), std::process::id());
        b.pids.retain(|(pid, _)| *pid == child.id());
        // Lo abre este test, que cuelga de una terminal.
        let closed = b.close();
        let _ = child.kill();
        assert_eq!(closed, 1);
        assert!(!child.wait().unwrap().success());
    }

    /// Enseña qué cerraría cada opción, sin cerrar nada. Con `RG_CLEAN_MENU`,
    /// abre también el menú y dice qué se eligió.
    #[test]
    #[ignore = "lee los procesos reales; puede abrir un menú"]
    fn real_processes() {
        let at = std::time::Instant::now();
        let all = processes();
        let [dev, tools] = [Group::Dev, Group::Tools].map(|g| Batch::of(g, &all, std::process::id()));
        println!("en {:?}", at.elapsed());
        for (n, b) in [("dev", &dev), ("tools", &tools)] {
            println!("{n}: {} | {} | {:?}", b.amount(), b.list(), b.pids);
        }
        if std::env::var_os("RG_CLEAN_MENU").is_some() {
            // SAFETY: todo en este hilo.
            println!("elegido: {}", unsafe { ask(&dev, &tools) });
        }
    }
}
