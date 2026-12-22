/* BlackFox AI Workstation — service worker.

   Стратегия намеренно «сеть вперёд»: кластер живой, и устаревший интерфейс
   поверх обновлённого хаба — источник трудноуловимых ошибок. Кэш нужен
   только чтобы приложение открылось без связи и показало последнее
   состояние вместо пустого экрана. Запросы /api/ не кэшируются никогда. */

const CACHE = "blackfox-shell-v113";
const SHELL = [
  "/", "/style.css", "/mobile.css", "/terminal.css", "/help.css", "/toolbox.css",
  "/app.js", "/reasoning_history.js", "/power.js", "/views.js", "/sensors_view.js", "/models_help.js", "/models_help_flags.js", "/models.js", "/models_extra.js", "/models_monitor.js",
  "/admin.js", "/security.js", "/logs.js", "/terminal.js", "/term_synapse.js", "/term_console.js", "/term_flow.js", "/term_shellref.js", "/term_usage.js", "/term_requests.js", "/term_cloud.js", "/term_mcp.js", "/lab.js", "/neurolab.js", "/sky.js", "/cognitive.js", "/legion.js", "/legion.css", "/builder.js", "/builder.css", "/toolbox.js", "/help.js", "/help_fig.js", "/help_fig2.js", "/help_fig3.js", "/help_ch1.js", "/help_ch2.js", "/help_ch3.js", "/help_ch4.js", "/help_ch5.js", "/help_ch6.js", "/atlases.js", "/agentsys.js", "/agentsys.css", "/mobile.js", "/shell.js", "/qr.js", "/connect.js", "/accounts.js",
  "/term_dev.js", "/term_studio.js", "/term_templates.js", "/term_mode.js", "/term_studio.css", "/hub_workspace.js", "/hub_workspace.css", "/work_platform.js", "/lab_bridge.js", "/memory_control.js", "/chat_drafts.js",
  "/icons/icon-192.png", "/icons/icon-512.png", "/manifest.webmanifest",
];

// R16 (аудит 12.11): страница грузит файлы с версией (/app.js?v=…), а предкэш лежал без неё — офлайн ничего не
// находилось. Теперь ключ кэша — путь без query, поиск — тоже по пути; список оболочки при установке дополняется
// всеми локальными скриптами и стилями из index.html, чтобы новый файл не выпадал из кэша, если его забыли вписать.
const STATIC = /^\/(?:icons\/)?[\w.-]+\.(?:js|css|png|svg|ico|webmanifest|woff2?)$/;

function cacheable(path) {
  return SHELL.includes(path) || STATIC.test(path);
}

async function shellList() {
  const list = new Set(SHELL);
  try {
    const html = await (await fetch("/", { cache: "no-store" })).text();
    for (const m of html.matchAll(/(?:src|href)="(\/[^"?#]+)(?:\?[^"]*)?"/g)) {
      if (STATIC.test(m[1])) list.add(m[1]);
    }
  } catch (_) { /* без сети — только базовый список */ }
  return [...list];
}

self.addEventListener("install", (e) => {
  e.waitUntil(
    Promise.all([caches.open(CACHE), shellList()])
      .then(([c, list]) => Promise.all(list.map(p => fetch(p, { cache: "no-store" })
        .then(res => res.ok ? c.put(p, res) : null).catch(() => null))))
      .catch(() => {})
      .then(() => self.skipWaiting()));
});

self.addEventListener("activate", (e) => {
  e.waitUntil(caches.keys()
    .then(keys => Promise.all(keys.filter(k => k.startsWith("blackfox-shell-") && k !== CACHE).map(k => caches.delete(k))))
    .then(() => self.clients.claim()));
});

self.addEventListener("fetch", (e) => {
  const req = e.request;
  if (req.method !== "GET") return;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  if (url.pathname.startsWith("/api/")) return;          // состояние кластера — только из сети
  // ссылки установки узла и приглашений (Bastion Э1/Э3: /e/<код>, /join/<код>) несут одноразовые коды — ни кэша, ни подмены
  if (url.pathname.startsWith("/e/") || url.pathname.startsWith("/join/")) return;
  if (url.pathname === "/lab" || url.pathname.startsWith("/lab/")) return;   // лаборатория NeuroLaB: ни кэша данных, ни подмены страницей хаба
  // Install scripts can contain enrollment credentials; installers and other
  // dynamic responses must never be persisted or served as an offline shell.
  const nav = req.mode === "navigate" && (url.pathname === "/" || url.pathname === "/index.html");
  if (!nav && !cacheable(url.pathname)) return;
  const key = nav ? "/" : url.pathname;

  e.respondWith(
    fetch(req)
      .then((res) => {
        if (res && res.ok && res.type === "basic") {
          const copy = res.clone();
          caches.open(CACHE).then(c => c.put(key, copy)).catch(() => {});
        }
        return res;
      })
      .catch(() => caches.match(key, { ignoreSearch: true })
        .then(hit => hit || (nav ? caches.match("/") : undefined))
        .then(hit => hit || Response.error()))
  );
});
