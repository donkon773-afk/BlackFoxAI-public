/* BlackFox AI Workstation — service worker.

   Стратегия намеренно «сеть вперёд»: кластер живой, и устаревший интерфейс
   поверх обновлённого хаба — источник трудноуловимых ошибок. Кэш нужен
   только чтобы приложение открылось без связи и показало последнее
   состояние вместо пустого экрана. Запросы /api/ не кэшируются никогда. */

const CACHE = "blackfox-shell-v79-ru-en";
const SHELL = [
  "/i18n.js", "/i18n-en.js",
  "/i18n.js", "/i18n-en.js",
  "/i18n.js", "/i18n-en.js",
  "/i18n.js", "/i18n-en.js",
  "/i18n.js", "/i18n-en.js",
  "/", "/style.css", "/mobile.css", "/terminal.css",
  "/app.js", "/reasoning_history.js", "/power.js", "/views.js", "/sensors_view.js", "/models.js",
  "/admin.js", "/security.js", "/logs.js", "/terminal.js", "/term_synapse.js", "/term_console.js", "/term_flow.js", "/term_shellref.js", "/term_usage.js", "/term_cloud.js", "/term_mcp.js", "/lab.js", "/neurolab.js", "/sky.js", "/cognitive.js", "/help.js", "/atlases.js", "/agentsys.js", "/agentsys.css", "/mobile.js", "/shell.js", "/qr.js", "/connect.js",
  "/term_dev.js", "/term_studio.js", "/term_templates.js", "/term_mode.js", "/term_studio.css", "/hub_workspace.js", "/hub_workspace.css", "/work_platform.js", "/chat_drafts.js",
  "/icons/icon-192.png", "/icons/icon-512.png", "/manifest.webmanifest",
];

self.addEventListener("install", (e) => {
  e.waitUntil(caches.open(CACHE).then(c => c.addAll(SHELL)).catch(() => {}).then(() => self.skipWaiting()));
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
  if (!SHELL.includes(url.pathname)) return;

  e.respondWith(
    fetch(req)
      .then((res) => {
        if (res && res.ok) {
          const copy = res.clone();
          caches.open(CACHE).then(c => c.put(req, copy)).catch(() => {});
        }
        return res;
      })
      .catch(() => caches.match(req).then(hit => hit || caches.match("/")))
  );
});
