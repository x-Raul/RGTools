# RG Tools

Reproductor de Apple Music, widget de la barra de tareas, mezclador de volumen y buscador de archivos para Windows, en una sola app que vive en la bandeja.

El reproductor abre `music.apple.com` (o Spotify, YouTube Music o la web que elijas) con WebView2, el motor que ya trae Windows. Lo demás son ventanas nativas hechas en Rust con Win32 y Direct2D. El instalador pesa unos 2,4 MB y el ejecutable, unos 7 MB.

[![Descargar RG Tools](https://img.shields.io/github/v/release/x-Raul/RGTools?label=Descargar&logo=windows&style=for-the-badge)](https://github.com/x-Raul/RGTools/releases/latest)

RG Tools no está afiliada a Apple. Para escuchar Apple Music necesitas una suscripción.

## Índice

- [Instalar](#instalar)
- [Uso](#uso)
- [Widget de la barra de tareas](#widget-de-la-barra-de-tareas)
- [Mezclador de volumen](#mezclador-de-volumen)
- [Buscador, Quick Look e IA local](#buscador-quick-look-e-ia-local)
- [Ajustes](#ajustes)
- [Personalizar el diseño](#personalizar-el-diseño)
- [Actualizaciones](#actualizaciones)
- [Privacidad](#privacidad)
- [Archivos que guarda](#archivos-que-guarda)
- [Problemas frecuentes](#problemas-frecuentes)
- [Limitaciones](#limitaciones)
- [Desarrollo](#desarrollo)
- [Licencia](#licencia)

## Instalar

Necesitas Windows 10 u 11 de 64 bits. Si falta WebView2 Runtime, el instalador lo descarga.

1. Entra en la [última versión](https://github.com/x-Raul/RGTools/releases/latest) y baja `RG-Tools_<versión>_x64-setup.exe` (en *Assets*).
2. Ábrelo. Instala la app solo para tu usuario, en `%LOCALAPPDATA%\RG Tools`.

Si vienes de una versión que se llamaba MusicRG, instala encima: tus ajustes, accesos directos e índices pasan a la carpeta nueva.

Para quitarla: *Configuración → Aplicaciones → RG Tools → Desinstalar*.

## Uso

| Acción | Qué pasa |
| --- | --- |
| Abrir RG Tools | Abre los ajustes. La música no se carga hasta que la pides. |
| Clic izquierdo en el icono de la bandeja | Abre los ajustes. |
| Clic derecho en el icono de la bandeja | Menú con lo que suena, los controles, **Pinned** (tus elementos de *Destacar* de Apple Music), **Music**, **Check for updates**, **Open logs folder** y **Quit**. |
| **Music** en la bandeja, la nota del mezclador o el título **Music service** en los ajustes | Abre el reproductor. |
| Cerrar la ventana del reproductor | Se esconde y la música sigue sonando. |
| Chincheta de la ventana del reproductor | La deja por encima de las demás ventanas, salvo cuando está maximizada. |
| Clic en el widget | Abre el mezclador. |
| **Ctrl+Espacio** | Abre el buscador. |
| **Espacio** sobre un archivo del Explorador | Abre Quick Look. |

La ventana del reproductor se puede encoger hasta 420×320 para usarla de minirreproductor. Las teclas multimedia del teclado también funcionan.

## Widget de la barra de tareas

Mientras suena algo, el widget muestra encima de la barra de tareas la carátula, el título, el artista, el progreso y los botones de pausa y siguiente. Cuando no suena nada se queda en un botón de volumen.

- La rueda del ratón cambia el volumen de Windows en pasos del 2 %.
- **Ctrl + rueda** cambia el estilo: **Classic** (barras de audio), **Dynamic** (olas de color) o **Pro** (olas como las del reproductor de One UI 9).
- Las barras y las olas siguen el audio que está sonando.
- También muestra lo que suena en otras apps que aparecen en los controles multimedia de Windows, como Spotify, VLC o un vídeo del navegador. Si suenan a la vez, RG Tools tiene prioridad. Se apaga en **Show other apps**.
- Se esconde con algo a pantalla completa, con la barra en vertical y mientras la barra está auto-ocultada.

Se coloca solo en el hueco libre de la barra. Si tapa algo, cierra RG Tools, pon en `%APPDATA%\RG Tools\settings.json` la distancia al borde izquierdo de la barra, en píxeles a escala del 100 %, y vuelve a abrirla:

```json
{
  "widget_offset": 200
}
```

Si el archivo ya tiene otros ajustes, añade solo la línea de `widget_offset`.

## Mezclador de volumen

Se abre con un clic en el widget. Arriba está lo que suena, con su barra de posición y los controles que admita esa app. Debajo, el volumen general y el de cada app con audio abierto en la salida por defecto. Son los mismos volúmenes que los del mezclador de Windows.

| Entrada | Qué hace |
| --- | --- |
| Arrastrar o pulsar en una barra | Cambia el volumen |
| Rueda | 2 % por muesca |
| ↑ ↓ o Tab | Cambia de fila |
| ← → | 1 % (con Ctrl, 10 %) |
| RePág / AvPág | 10 % |
| Inicio / Fin | 0 % / 100 % |
| Espacio o M | Silencia |
| Esc, o clic fuera | Cierra |

**Open RG** abre los ajustes y el botón de la nota, el reproductor.

## Buscador, Quick Look e IA local

### Buscador

**Ctrl+Espacio** busca por nombre archivos, carpetas y programas en todos los discos fijos. Si otra app ya usa ese atajo, el buscador no se activa.

| Tecla | Qué hace |
| --- | --- |
| Intro | Abre el resultado |
| Ctrl+Intro | Lo enseña en su carpeta |
| Ctrl+Mayús+Intro | Lo abre como administrador |
| Ctrl+Y, o Espacio al recorrer la lista | Quick Look |
| Ctrl+C | Copia la ruta |
| Ctrl+I | Solo imágenes (como escribir `img:`; para vídeos, `vid:`) |
| Tab | Pregunta sobre el archivo de texto elegido (con IA local) |
| AvPág, mantenida | Busca por voz, o abre una app si dices «abre…» (con `whisper-server`) |

### Quick Look

**Espacio** enseña en grande el archivo elegido en el Explorador, como en Mac. Con ← y → pasas al anterior o al siguiente; con Espacio o Esc lo cierras. Muestra imágenes, texto y carpetas. Para PDF, Office, vídeo y el resto usa el visor o la miniatura de Windows.

### IA local

Es opcional y no viene con la app. Añade al buscador la búsqueda por significado, las preguntas sobre archivos de texto y la voz. Necesita `llama-server` ([llama.cpp](https://github.com/ggml-org/llama.cpp)) y modelos `.gguf`; para la voz, `whisper-server` ([whisper.cpp](https://github.com/ggml-org/whisper.cpp)).

Las rutas se configuran en `%APPDATA%\RG Tools\ai.json`. Las que trae apuntan a `S:\MusicRG-AI`, así que en otro PC hay que cambiarlas y reiniciar RG Tools. Sin modelos, el buscador sigue funcionando por nombre.

## Ajustes

### Performance

- **Timer resolution 0.5 ms** pide a Windows el temporizador más fino mientras RG Tools esté abierta. Gasta algo más de energía.
- **Apply to games** extiende esa petición a todo el sistema. Desde Windows 10 2004 la resolución va por proceso, y sin esto los juegos no la notan. Escribe `GlobalTimerResolutionRequests` en el registro, pide permiso de administrador y necesita reiniciar Windows.

### Music

- **Music service** elige qué abre el reproductor: Apple Music, Spotify, YouTube Music, una dirección `https://` propia u **Off**. Con **Off** no se abre ningún proceso de navegador.
- **Free memory when idle** cierra el reproductor cuando su ventana lleva ese tiempo cerrada y no suena nada (30 minutos por defecto). **Instant** lo cierra al cerrar la ventana, aunque esté sonando.

### Widget

- **Taskbar widget**, **Widget style** y **Show other apps**: ver [Widget](#widget-de-la-barra-de-tareas).
- **Accent color** cambia el color de toda la app. **Windows** usa el del sistema y **Song**, el de la carátula de lo que suena.
- **Song colors on music bars** pone el color de la canción en el mezclador, el widget y la barra del reproductor, y deja el acento elegido para lo demás.
- **Flat audio bars** apoya las barras en una base en vez de centrarlas.

### Search

- **Quick Look with Space in Explorer** y **Local AI search** encienden o apagan esas funciones.
- **Keep search ready** es el tiempo que el índice sigue en memoria después de cerrar el buscador.
- **Drives to search** elige los discos.

### System

- **Start with Windows** arranca solo el widget y la bandeja, sin cargar la música.
- **Caps Lock toast** muestra un aviso al activar o desactivar Bloq Mayús.
- **Glow** pone o quita el brillo alrededor del color de acento.
- **Taskbar background** deja la barra de tareas de Windows 11 transparente (**Clear**) o esmerilada (**Blur**). Para eso carga una DLL pequeña en el Explorador, y algunos antivirus avisan. Al volver a **Windows** o cerrar RG Tools, la barra queda como estaba.
- **Meters on the taskbar** pone pastillas junto al reloj. Puedes elegir varias y todas vienen apagadas. Se esconden con algo a pantalla completa. Si con muchas ventanas abiertas no caben entre los iconos y el reloj, las que sobran pasan a la izquierda de los iconos, junto al widget de música; si tampoco caben ahí, se esconden hasta que haya sitio.
  - **CPU** y **RAM** leen el uso cada 2 segundos. Al pulsar CPU se abre el Administrador de tareas. RAM lo abre también con un clic, y además limpia los procesos de desarrollo que se quedan abiertos (node, python, bun, deno...): con el clic derecho sale un menú para elegir entre los tuyos y los servidores que mantienen Claude y los editores, y con doble clic se cierran todos sin preguntar, mientras una franja de luz barre la pastilla y enseña cuánta memoria se ha liberado.
  - **Windows disk** enseña los GB libres del disco de Windows, y al pulsarla se abre ese disco.
  - **Other disks** es un círculo con un anillo por cada uno de los demás discos fijos, por orden de letra de fuera adentro. El anillo se llena con lo ocupado, y cada disco lleva un tono parecido al color de acento. Caben tres; si hay más, salen los más llenos. Al pulsarlo se abre **Este equipo**.
- **Keep PC awake** impide que el PC se suspenda y que se apague la pantalla.
- **Screen care** apaga la pantalla si no tocas el ratón ni el teclado durante el tiempo elegido, aunque **Keep PC awake** esté activo. No lo hace con algo a pantalla completa. Para otro tiempo, usa `"screen_off_minutes"` en `settings.json` (de 1 a 240).

## Personalizar el diseño

Para cambiar el aspecto de Apple Music dentro de la app, crea `%APPDATA%\RG Tools\theme.css` con tu CSS y reinicia RG Tools (**Quit** en la bandeja y ábrela otra vez). Se aplica después del tema incluido, así que tus reglas mandan:

```css
:root {
  --rg-bg: #101018;
}
```

| Variable | Valor por defecto | Para qué sirve |
| --- | --- | --- |
| `--rg-accent` | el de **Accent color** | Botones, selección, foco y controles |
| `--rg-bg` | `#0b0b0f` | Fondo de la página y de la barra lateral |
| `--rg-surface` | `#14141a` | Fondo de la barra del reproductor |
| `--rg-line` | `rgba(255,255,255,0.07)` | Líneas separadoras |

El tema incluido está en [`src-tauri/inject/theme.css`](src-tauri/inject/theme.css). Solo se aplica a Apple Music; las demás webs conservan su diseño.

## Actualizaciones

RG Tools consulta los releases de este repositorio 20 segundos después de arrancar y luego cada 6 horas. Si hay una versión nueva, el menú de la bandeja muestra **Install update vX.Y.Z**. No instala nada hasta que lo pulsas; entonces se cierra, se actualiza y se vuelve a abrir.

Cada instalador va firmado con la clave del proyecto. Si la firma no coincide, la app no lo instala.

## Privacidad

RG Tools no tiene telemetría ni cuentas propias. Se conecta a GitHub para buscar actualizaciones y a los servidores de Apple para las carátulas. La web del reproductor hace sus propias conexiones, como en cualquier navegador.

- **Audio:** las barras escuchan lo que suena en el PC, nunca el micrófono. Se calculan en memoria y no se guarda nada.
- **Micrófono:** solo lo usa la búsqueda por voz mientras mantienes AvPág, 15 segundos como mucho. Lo procesa `whisper-server` en tu PC y no se guarda.
- **Teclado:** el aviso de Bloq Mayús y Quick Look reciben las pulsaciones de Windows, miran solo la tecla que necesitan y no guardan ninguna. Al apagar Quick Look en el Explorador se quita su hook de teclado.
- **Archivos:** el buscador guarda en tu PC los nombres de archivos y carpetas de tus discos. Con la IA local instalada lee también el texto de Documentos, Escritorio y Descargas, y las imágenes de esas carpetas y de Imágenes. La IA solo se conecta a servidores de tu propio equipo.

## Archivos que guarda

| Ruta | Contenido |
| --- | --- |
| `%APPDATA%\RG Tools\settings.json` | Ajustes. Al lado, `.bak` es la última copia buena y `.bad`, el archivo dañado si lo hubo. |
| `%APPDATA%\RG Tools\ai.json` | Rutas y opciones de la IA local |
| `%APPDATA%\RG Tools\theme.css` | Tu tema, si lo creas |
| `%LOCALAPPDATA%\RG Tools\` | El programa instalado |
| `%LOCALAPPDATA%\RG Tools\search.idx` | Índice de nombres del buscador |
| `%LOCALAPPDATA%\RG Tools\vectors.idx` | Índice de la IA local: rutas y vectores, sin el texto |
| `%LOCALAPPDATA%\RG Tools\logs\` | Registro de errores, sin canciones, búsquedas ni nombres de archivos |
| `%LOCALAPPDATA%\com.xraul.musicrg\` | Perfil de WebView2: sesión, cookies y caché |

Desinstalar la app no borra tus ajustes, los índices, los registros ni la sesión. Para cerrar sesión en todas las webs, sal de RG Tools y borra `%LOCALAPPDATA%\com.xraul.musicrg\`.

## Problemas frecuentes

**Quiero saber qué ha fallado.** Clic derecho en la bandeja → **Open logs folder**. Si abres un issue, adjunta `rgtools.log`.

**La app ha desaparecido.** Windows Defender ha borrado alguna vez `musicrg.exe` por un falso positivo. Míralo en *Seguridad de Windows → Historial de protección*.

**El reproductor sale en blanco.** Puede faltar WebView2 Runtime. Vuelve a ejecutar el instalador, que lo descarga.

**Apple Music no reproduce nada.** WebView2 descarga Widevine (el DRM) la primera vez. Espera un minuto con el reproductor abierto, reinicia la app y comprueba que un firewall no bloquee esa descarga.

**Los controles de la bandeja no hacen nada.** Necesitan el reproductor abierto, con la sesión iniciada y la página cargada.

**Mi `theme.css` no se aplica.** Cerrar la ventana solo la esconde: sal con **Quit**. Si una regla sigue sin efecto, añádele `!important`.

**El widget no aparece.** Comprueba **Taskbar widget** en los ajustes y que no haya nada a pantalla completa.

## Limitaciones

- El tema depende de la web de Apple Music. Si Apple la cambia, algunas partes pueden dejar de verse bien.
- El widget sale solo en la barra de tareas principal.
- En Windows 10 las barras siguen todo el audio del PC, porque la captura por proceso necesita la build 20348 o posterior.
- **Taskbar background** y el color de la barra de título son solo para Windows 11.
- El panel de volumen de Windows muestra el reproductor como `msedgewebview2.exe`.

## Desarrollo

Necesitas [Rust](https://rustup.rs) estable (`x86_64-pc-windows-msvc`), Visual Studio Build Tools con «Desarrollo para el escritorio con C++» y la CLI de Tauri:

```powershell
cargo install tauri-cli --version "^2" --locked
```

| Comando | Qué hace |
| --- | --- |
| `powershell -File scripts/run.ps1` | Compila en debug, abre la app y la recompila al guardar. Cierra antes la RG Tools que esté abierta. |
| `powershell -File scripts/run.ps1 -Release` | Compila y abre la versión optimizada |
| `cargo tauri build` | Crea el instalador en `src-tauri/target/release/bundle/nsis/` |
| `cargo test` (en `src-tauri`) | Pruebas. Las que usan audio, discos o ventanas de verdad están marcadas `#[ignore]`. |
| `powershell -File scripts/publish.ps1` | Crea en `publish/` el instalador firmado, sin publicarlo. Necesita la clave privada. |

El ejecutable, el identificador `com.xraul.musicrg` y algunos nombres del código siguen siendo `musicrg`, el nombre anterior de la app.

### Estructura

```
src-tauri/
├─ src/
│  ├─ main.rs            arranque, ventana del reproductor y comandos de la página
│  ├─ player.rs          qué web abre el reproductor y cuándo se descarga
│  ├─ tray.rs            menú de la bandeja (iconos en menu_icons.rs)
│  ├─ panel.rs           ventana de ajustes
│  ├─ settings.rs        settings.json, colores y carpetas de la app
│  ├─ overlay.rs         widget y aviso de Bloq Mayús (CPU, RAM y discos en overlay/stats.rs)
│  ├─ audio.rs           captura de audio y FFT
│  ├─ bars.rs, waves.rs, swell.rs   dibujo de las barras y las olas
│  ├─ media.rs, art.rs   lo que suena en Windows y las carátulas
│  ├─ mixer*.rs          mezclador: ventana, sesiones de audio y controles
│  ├─ search/            buscador: índice, ventana, miniaturas y voz
│  ├─ quicklook/         vista previa y hook del Explorador
│  ├─ ai/                IA local: servidores, índice vectorial y voz a texto
│  ├─ taskbar.rs, timer.rs, awake.rs, screen.rs   ajustes de Windows
│  └─ updater.rs, autostart.rs, log.rs
├─ tap/                  DLL de Taskbar background, que se carga en el Explorador
├─ inject/               tema y scripts que se inyectan en la web
├─ capabilities/         qué puede pedir music.apple.com a la app
└─ windows/hooks.nsh     pasos propios del instalador
```

Apple Music solo puede llamar a tres comandos de la app: avisar de lo que suena, usar los botones de la ventana y mandar la lista de *Destacar*. Las otras webs no pueden llamar a ninguno; reciben un script pequeño (`media-bridge.js`) para los controles de reproducción.

### Publicar una versión

[`build.yml`](.github/workflows/build.yml) pasa las pruebas y clippy en cada push. En las ramas compila además un instalador sin firmar (artefacto `RG-Tools-windows`) y prueba la actualización desde las versiones que se llamaban MusicRG. Con una etiqueta `v*` compila, firma y publica el release.

1. Cambia la versión en `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `package.json` y `package-lock.json`.
2. Haz commit y push, y espera a que la rama pase.
3. Crea la etiqueta `v<versión>` y súbela. Si no coincide con `tauri.conf.json`, el release falla.

La clave privada del actualizador está fuera del repositorio (`%USERPROFILE%\.tauri\musicrg.key`) y en el secret `TAURI_SIGNING_PRIVATE_KEY` del entorno `release`. Si se pierde, las copias instaladas no podrán actualizarse solas.

## Licencia

© 2026 Raúl González. Todos los derechos reservados.

Puedes ver el código e instalar y usar las versiones oficiales para uso personal. Para copiarlo, modificarlo o redistribuirlo necesitas permiso. Los términos completos están en [LICENSE](LICENSE).
