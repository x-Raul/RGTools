// Se ejecuta antes que la página en cada navegación. __RG_CSS__ lo sustituye Rust.
(() => {
  // Va después de `media-bridge.js`, que ya dejó `window.__rg`: este se monta
  // encima (MusicKit) y usa el puente de respaldo.
  if (window.top !== window || window.__rgShell) return;
  window.__rgShell = true;
  const bridge = window.__rg || null;

  // Hoja construida: no la bloquea la CSP de la página y no toca el DOM.
  let sheet = null;
  try {
    sheet = new CSSStyleSheet();
    sheet.replaceSync(__RG_CSS__);
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
  } catch (_) {}

  // Color de acento elegido en los ajustes. Cambia el del tema (la primera
  // regla), así el theme.css del usuario, que va después, sigue mandando. Se
  // guarda para las recargas junto a la marca de esta ventana (color@momento).
  const BAKED_ACCENT = __RG_ACCENT__;
  // El acento es el de la canción: las olas llevan los tonos de la carátula.
  // Con un color fijo, todas son de ese color.
  let fromCover = __RG_FROM_COVER__;
  // Color solo de la barra de música (el de la canción); vacío = el acento.
  const paintMusic = (c) => {
    const st = document.documentElement && document.documentElement.style;
    if (!st) return;
    if (/^#[0-9a-f]{6}$/.test(c || "")) st.setProperty("--rg-music", c);
    else st.removeProperty("--rg-music");
  };
  let music = __RG_MUSIC__;
  let glowOn = __RG_GLOW__; // halo de luz en la barra de música
  const paintAccent = (c) => {
    const rule = sheet && [...sheet.cssRules].find((r) => r.style && r.style.getPropertyValue("--rg-accent"));
    if (rule && /^#[0-9a-f]{6}$/.test(c)) rule.style.setProperty("--rg-accent", c);
  };
  try {
    const [c, over, song, m, g] = (localStorage.getItem("rg-accent") || "").split("|");
    if (c && over === BAKED_ACCENT) {
      paintAccent(c);
      fromCover = song === "true";
      music = m;
      glowOn = g !== "false";
    }
  } catch (_) {}
  paintMusic(music);
  document.addEventListener("DOMContentLoaded", () => paintMusic(music));

  // Ventana sin foco u oculta => se pausan animaciones y vídeos mudos
  // (las carátulas animadas); el audio no se toca.
  const paused = new Set();
  const setIdle = (idle) => {
    const root = document.documentElement;
    if (!root) return;
    root.classList.toggle("rg-idle", idle);
    if (idle) {
      for (const v of document.querySelectorAll("video")) {
        if (v.muted && !v.paused) {
          v.pause();
          paused.add(v);
        }
      }
    } else {
      for (const v of paused) if (v.isConnected) v.play().catch(() => {});
      paused.clear();
    }
  };
  addEventListener("blur", () => setIdle(true));
  addEventListener("focus", () => setIdle(false));
  document.addEventListener("visibilitychange", () => setIdle(document.hidden || !document.hasFocus()));

  // Controles para el menú de la bandeja.
  const kit = () => {
    try {
      return window.MusicKit && window.MusicKit.getInstance();
    } catch (_) {
      return null;
    }
  };
  // Siempre a 256 kbps, lo máximo de la web. MusicKit elige 64 si cree que la
  // red va lenta, y lo puede cambiar solo. Vale desde la canción siguiente.
  const HIGH = 256;
  let tuned = null;
  const keepHigh = () => {
    const m = kit();
    if (!m) return;
    try {
      if (m.bitrate !== HIGH) m.bitrate = HIGH;
      if (tuned === m) return;
      tuned = m;
      m.addEventListener("playbackBitrateDidChange", keepHigh);
    } catch (_) {}
  };
  for (const ev of ["musickitloaded", "musickitconfigured"]) document.addEventListener(ev, () => setTimeout(keepHigh, 0));

  // La letra, de la misma API que usa la página y con la sesión del usuario.
  // "1:02:03.5", "1:02.3" o "62.3" (con o sin "s") -> segundos.
  const secs = (s) => (s || "").replace(/s$/, "").split(":").reduce((t, n) => t * 60 + (parseFloat(n) || 0), 0);
  // TTML -> [[segundos, texto]...]; sin tiempos, todo a cero.
  const readWords = (ttml) => {
    const doc = new DOMParser().parseFromString(ttml, "text/xml");
    return Array.from(doc.getElementsByTagNameNS("*", "p"), (p) => [secs(p.getAttribute("begin")), p.textContent || ""]);
  };
  const wordsOf = async (id) => {
    const m = kit();
    const r = await m.api.music(`/v1/catalog/${m.storefrontId}/songs/${id}/lyrics`);
    const d = r && r.data && r.data.data && r.data.data[0];
    return readWords((d && d.attributes && d.attributes.ttml) || "");
  };
  const wordsNow = async (title) => {
    // Al cambiar de canción, Windows puede enterarse un poco antes que MusicKit.
    for (let i = 0; i < 8; i++) {
      const m = kit();
      const it = m && m.nowPlayingItem;
      const at = (it && it.attributes) || {};
      if (it && (it.title || at.name) === title) {
        const pp = at.playParams || {};
        // En la biblioteca, el id del catálogo va aparte.
        const id = pp.catalogId || pp.id || it.id;
        return /^\d+$/.test(id) ? wordsOf(id) : [];
      }
      await new Promise((r) => setTimeout(r, 400));
    }
    return [];
  };

  // Lo que hay en "Destacar", en el orden de la barra lateral. Rust solo
  // recibe los nombres; al pulsar uno en la bandeja pide la posición.
  let pins = [];
  window.__rg = {
    hasBridge: true,
    cmd(name) {
      const m = kit();
      // MusicKit aún sin cargar (o recreándose): lo hace el puente.
      if (!m) return bridge && bridge.cmd(name);
      if (name === "toggle") return m.isPlaying ? m.pause() : m.play();
      if (name === "next") return m.skipToNextItem();
      if (name === "prev") return m.skipToPreviousItem();
    },
    // La barra de posición del mezclador: Apple Music no atiende el "seek"
    // de los controles multimedia de Windows, así que va directo a MusicKit.
    seek(secs) {
      const m = kit();
      if (m && typeof m.seekToTime === "function") {
        Promise.resolve(m.seekToTime(secs)).catch(() => {});
        return;
      }
      if (bridge) return bridge.seek(secs);
      const media = document.querySelector("audio, video");
      if (media) media.currentTime = secs;
    },
    playPin(i) {
      const m = kit();
      const p = pins[i];
      if (!m || !p) return;
      m.setQueue({ [p.kind]: p.id, startPlaying: true }).catch(() => {});
    },
    // El notch pide la letra de lo que suena. Se contesta siempre, aunque sea
    // con una lista vacía, para que no se quede esperando.
    lyrics(turn, title) {
      const answer = (lines) => {
        try {
          const ipc = window.__TAURI_INTERNALS__;
          if (ipc) ipc.invoke("lyrics", { turn, lines }).catch(() => {});
        } catch (_) {}
      };
      wordsNow(title).then(answer, () => answer([]));
    },
    // Rust avisa cuando "Always on top" cambia desde la bandeja.
    setOnTop(on) {
      showOnTop(on);
    },
    // Rust avisa cuando el estilo del widget cambia (bandeja, ajustes o
    // Ctrl + rueda): "classic", "dynamic" o "v2" (o true/false, como antes).
    setAccent(c, song, m, g) {
      paintAccent(c);
      music = m || "";
      glowOn = g !== false;
      paintMusic(music);
      fromCover = !!song;
      try {
        localStorage.setItem("rg-accent", `${c}|${BAKED_ACCENT}|${fromCover}|${music}|${glowOn}`);
      } catch (_) {}
    },
    setDynamic(on) {
      setStyle(on);
    },
  };

  // La lista sale de la API de la biblioteca (la misma que usa la página).
  // Se vuelve a pedir solo cuando cambia lo que se ve en Destacar.
  let pinsKey = null;
  let pinsSent = null;
  let pinsWait = 0;
  const loadPins = async () => {
    const m = kit();
    if (!m || !m.isAuthorized) {
      // MusicKit aún cargando (o sin sesión): se reintenta un rato.
      if (pinsWait++ < 40) setTimeout(loadPins, 3000);
      return;
    }
    pinsWait = 0;
    try {
      const r = await m.api.music("/v1/me/library/pins");
      pins = ((r && r.data && r.data.data) || [])
        .map((d) => {
          const at = d.attributes || {};
          const pp = at.playParams || {};
          return { name: at.name || "", kind: pp.kind, id: pp.id };
        })
        .filter((p) => p.name && p.id && ["playlist", "album", "song", "station"].includes(p.kind));
    } catch (_) {
      return;
    }
    const names = pins.map((p) => p.name);
    const key = JSON.stringify(names);
    if (key === pinsSent) return;
    pinsSent = key;
    try {
      const ipc = window.__TAURI_INTERNALS__;
      if (ipc) ipc.invoke("pins", { names }).catch(() => {});
    } catch (_) {}
  };
  // La página cambia el DOM sin parar: como mucho una comprobación por segundo.
  let pinsCheck = 0;
  const watchPins = () => {
    if (pinsCheck) return;
    pinsCheck = setTimeout(() => {
      pinsCheck = 0;
      const folder = document.querySelector('[data-testid="library.pins.folder"]');
      const li = folder && folder.closest("li");
      const key = li ? li.textContent : "";
      if (key === pinsKey) return;
      pinsKey = key;
      loadPins();
    }, 1000);
  };
  new MutationObserver(watchPins).observe(document, { childList: true, subtree: true });

  // Ventana sin barra de título: botones propios arriba a la derecha y la
  // franja superior de la página sirve para arrastrar (doble clic = maximizar).
  // Rust contesta si "Always on top" está activo: así la chincheta siempre
  // dice la verdad, también tras recargar la página.
  const ctl = (action) => {
    try {
      const ipc = window.__TAURI_INTERNALS__;
      if (ipc) ipc.invoke("window_ctl", { action }).then(showOnTop, () => {});
    } catch (_) {}
  };
  let pin = null;
  let onTop = false;
  function showOnTop(on) {
    onTop = on === true;
    if (!pin) return;
    pin.textContent = onTop ? "\uE842" : "\uE718"; // chincheta llena / vacía
    pin.title = onTop ? "Stop keeping on top" : "Always on top";
    pin.setAttribute("aria-pressed", String(onTop));
  }
  const DRAG_H = 32;
  let host = null;
  const mountChrome = () => {
    if (host && host.isConnected) return;
    host = document.createElement("div");
    host.style.cssText = "position:fixed;top:0;right:0;z-index:2147483647;display:flex;";
    // Shadow DOM: los estilos de Apple no le afectan y viceversa.
    const root = host.attachShadow({ mode: "closed" });
    const css = new CSSStyleSheet();
    css.replaceSync(`
      button { all: unset; width: 46px; height: ${DRAG_H}px; display: grid; place-items: center;
        font: 10px "Segoe Fluent Icons", "Segoe MDL2 Assets"; color: rgba(255,255,255,.85); }
      button:hover { background: rgba(255,255,255,.08); }
      button:active { background: rgba(255,255,255,.05); }
      button.x:hover { background: #c42b1c; color: #fff; }
      button.x:active { background: #b22a1b; }
      button.pin[aria-pressed="true"] { color: var(--rg-accent, #ff4d6d); }
    `);
    root.adoptedStyleSheets = [css];
    const btn = (action, glyph, label, cls) => {
      const b = document.createElement("button");
      b.textContent = glyph;
      b.title = label;
      b.setAttribute("aria-label", label);
      if (cls) b.className = cls;
      b.addEventListener("click", () => ctl(action));
      root.append(b);
      return b;
    };
    pin = btn("on_top", "\uE718", "Always on top", "pin");
    showOnTop(onTop);
    ctl("state");
    btn("minimize", "", "Minimize");
    const max = btn("maximize", "", "Maximize");
    btn("close", "", "Close", "x");
    const sync = () => {
      const full = outerWidth >= screen.availWidth && outerHeight >= screen.availHeight;
      max.textContent = full ? "" : "";
      max.title = full ? "Restore" : "Maximize";
    };
    addEventListener("resize", sync);
    sync();
    document.documentElement.append(host);
  };
  if (document.documentElement) mountChrome();
  document.addEventListener("DOMContentLoaded", mountChrome);
  document.addEventListener(
    "mousedown",
    (e) => {
      if (e.button !== 0 || e.clientY >= DRAG_H || e.target === host) return;
      const t = e.target instanceof Element ? e.target : null;
      if (t && t.closest("a,button,input,textarea,select,label,[role=button],[role=link],[role=slider],[contenteditable]")) return;
      e.preventDefault();
      ctl(e.detail === 2 ? "maximize" : "drag");
    },
    true,
  );

  // "Sonando ahora" para el widget de la barra de tareas (lo dibuja Rust).
  // Todo por eventos, nada de sondeo:
  // - play/pausa: eventos del propio <audio>/<video> (capturados en document,
  //   no dependen de MusicKit, que a veces recrea su reproductor);
  // - título/artista/carátula: MusicKit si está, si no la Media Session, y se
  //   vuelve a leer cada vez que la página cambia navigator.mediaSession.metadata.
  let last = "";
  let playing = false;
  const send = (msg) => {
    const key = JSON.stringify(msg);
    if (key === last) return;
    last = key;
    try {
      const ipc = window.__TAURI_INTERNALS__;
      if (ipc) ipc.invoke("now_playing", msg).catch(() => {});
    } catch (_) {}
  };
  const report = () => {
    keepHigh();
    const m = kit();
    const it = m && m.nowPlayingItem;
    const at = (it && it.attributes) || {};
    const meta = navigator.mediaSession && navigator.mediaSession.metadata;
    const title = (it && it.title) || at.name || (meta && meta.title) || "";
    const artist = (it && it.artistName) || at.artistName || (meta && meta.artist) || "";
    let art = "";
    const tpl = (it && it.artwork && it.artwork.url) || (at.artwork && at.artwork.url);
    if (tpl) art = tpl.replace("{w}", "96").replace("{h}", "96").replace("{f}", "jpg");
    else if (meta && meta.artwork && meta.artwork.length) art = meta.artwork[meta.artwork.length - 1].src;
    tint((it && it.artwork) || at.artwork);
    // Posición y duración para la barra de progreso del widget.
    const pos = (m && m.currentPlaybackTime) || 0;
    const dur = (m && m.currentPlaybackDuration) || 0;
    // Para el estado de Discord: el álbum, la carátula en grande y el enlace.
    const album = (it && it.albumName) || at.albumName || (meta && meta.album) || "";
    const cover = tpl ? tpl.replace("{w}", "512").replace("{h}", "512").replace("{f}", "jpg") : art;
    const id = at.playParams && at.playParams.catalogId;
    const link = at.url || (id && m.storefrontId ? `https://music.apple.com/${m.storefrontId}/song/${id}` : "");
    send({ playing: playing && !!title, title, artist, art, pos, dur, album, cover, link });
  };

  // Color dinámico de la barra del reproductor (la píldora de abajo), como el
  // reproductor de One UI: Apple ya da los colores de cada carátula
  // (bgColor, textColor1-4), así que no hace falta leer la imagen. El CSS
  // (theme.css, `html.rg-art`) los usa y los funde al cambiar de canción.
  const hsl = (hex) => {
    const n = parseInt(hex, 16);
    if (!/^[0-9a-f]{6}$/i.test(hex) || Number.isNaN(n)) return null;
    const r = (n >> 16) / 255, g = ((n >> 8) & 255) / 255, b = (n & 255) / 255;
    const max = Math.max(r, g, b), min = Math.min(r, g, b), d = max - min;
    const l = (max + min) / 2;
    const s = d === 0 ? 0 : d / (1 - Math.abs(2 * l - 1));
    let h = 0;
    if (d) h = max === r ? ((g - b) / d) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
    return { h: (h * 60 + 360) % 360, s, l, c: d };
  };
  const css = (c) => `hsl(${c.h.toFixed(0)} ${(c.s * 100).toFixed(0)}% ${(c.l * 100).toFixed(0)}%)`;
  let lastTint = "";
  const tint = (artwork) => {
    const root = document.documentElement;
    if (!root) return;
    const list = artwork
      ? [artwork.bgColor, artwork.textColor1, artwork.textColor2, artwork.textColor3, artwork.textColor4]
          .filter(Boolean)
          .map(hsl)
          .filter(Boolean)
      : [];
    const key = list.map(css).join();
    if (key === lastTint) return;
    lastTint = key;
    if (!list.length) {
      root.classList.remove("rg-art");
      return;
    }
    // Fondo: el color de fondo de la carátula, oscurecido para que el texto
    // blanco se lea siempre.
    const bg = { ...list[0] };
    bg.l = Math.min(bg.l, 0.2);
    bg.s = Math.min(bg.s, 0.65);
    const st = root.style;
    st.setProperty("--rg-art-bg", css(bg));
    root.classList.add("rg-art");
  };

  // Estilo del widget, que sigue también esta barra: "classic" (la de
  // antes), "dynamic" o "v2" (los dos, con los colores de la carátula). Rust pone el valor de los ajustes en __RG_DYNAMIC__
  // al crear la ventana y avisa con __rg.setDynamic al cambiarlo. Se guarda
  // aquí para las recargas junto al valor de Rust sobre el que se puso: si
  // Rust trae otro distinto, el suyo es más nuevo y gana.
  const BAKED = __RG_DYNAMIC__;
  // "v1" ya no existe: pasa a "v2".
  const norm = (v) => (v === "v1" ? "v2" : v === true ? "dynamic" : v === false ? "classic" : ["classic", "dynamic", "v2"].includes(v) ? v : "dynamic");
  let style = (() => {
    try {
      const [v, over] = (localStorage.getItem("rg-style") || "").split("|");
      if (v && over === norm(BAKED)) return norm(v);
    } catch (_) {}
    return norm(BAKED);
  })();
  let dynamic = style !== "classic";
  const markDynamic = () => {
    const root = document.documentElement;
    if (!root) return;
    root.classList.toggle("rg-dyn", dynamic);
  };
  const setStyle = (v) => {
    style = norm(v);
    dynamic = style !== "classic";
    try {
      localStorage.setItem("rg-style", `${style}|${norm(BAKED)}`);
    } catch (_) {}
    markDynamic();
  };
  markDynamic();
  document.addEventListener("DOMContentLoaded", markDynamic);

  // Apple Music usa varios elementos de audio (la canción y la siguiente
  // precargada): suena si CUALQUIERA de ellos suena, no el último que avisó.
  const media = new Set();
  const onMedia = (e) => {
    const el = e.target;
    if (!(el instanceof HTMLMediaElement)) return;
    media.add(el);
    let any = false;
    for (const x of media) {
      if (!x.isConnected && x.paused) media.delete(x);
      // Los vídeos mudos son carátulas animadas, no la música.
      else if (!x.muted && !x.paused && !x.ended) any = true;
    }
    playing = any;
    report();
  };
  for (const ev of ["playing", "pause", "ended", "emptied", "seeked"]) {
    document.addEventListener(ev, onMedia, true);
  }
  try {
    const d = Object.getOwnPropertyDescriptor(MediaSession.prototype, "metadata");
    Object.defineProperty(MediaSession.prototype, "metadata", {
      configurable: true,
      enumerable: d.enumerable,
      get: d.get,
      set(v) {
        d.set.call(this, v);
        setTimeout(report, 0);
      },
    });
  } catch (_) {}
  addEventListener("pagehide", () => send({ playing: false, title: "", artist: "", art: "" }));
})();
