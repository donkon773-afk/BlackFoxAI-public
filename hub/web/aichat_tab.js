"use strict";
// Вкладки «Чат ИИ» и «Оркестратор»: клиент /app (web/app/) внутри хаба. Тот же источник — вход, cookie и CSRF общие; кадр
// грузится при первом открытии вкладки и дальше живёт, поэтому переключение вкладок не обрывает ответ модели.
// «Применить» во вкладке «Оркестратор» приходит сюда сообщением: хаб открывает «Чат ИИ» и передаёт ему шаблон.
const AiChat = {
  FRAMES: { aichat: ["aiChatFrame", "/app/?embed=1"], orch: ["orchFrame", "/app/orch.html?embed=1"] },
  open(tab) {
    const [id, src] = this.FRAMES[tab || "aichat"], f = $(id);
    if (!f) return null;
    if (!f.getAttribute("src")) { f.src = src; return f; }
    // кадр открылся до входа в хаб и показывает своё окно входа: после входа хаба он перечитывается с той же сессией
    let stale = false;
    try { stale = !!f.contentDocument?.getElementById("authOverlay") && !!Auth.token; } catch (e) {}
    if (stale) f.contentWindow.location.reload();
    return f;
  },
  applyTemplate(id) {
    UI.showTab("aichat");
    const f = $("aiChatFrame");
    const send = () => f.contentWindow.postMessage({ type: "bf-orch-apply", id }, location.origin);
    // кадр «Чата ИИ» мог ещё не загрузиться: ждём, пока его клиент запустится
    let tries = 0;
    const wait = () => {
      let ready = false;
      try { ready = f.contentDocument?.readyState === "complete" && !!f.contentDocument.getElementById("clModelName")?.textContent.trim(); } catch (e) {}
      if (ready) return setTimeout(send, 300);
      if (++tries < 60) setTimeout(wait, 250);
    };
    wait();
  },
};
(() => {
  const show = UI.showTab.bind(UI);
  UI.showTab = function (name, silent) { show(name, silent); if (AiChat.FRAMES[name]) AiChat.open(name); };
  // вход в хаб, пока вкладка уже открыта
  window.addEventListener("storage", e => { if (e.key === "bf.auth" && AiChat.FRAMES[UI.tab]) AiChat.open(UI.tab); });
  window.addEventListener("message", e => {
    if (e.origin !== location.origin || !e.data || e.data.type !== "bf-orch-apply" || typeof e.data.id !== "string") return;
    if (e.source !== $("orchFrame")?.contentWindow) return;          // только из вкладки «Оркестратор»
    AiChat.applyTemplate(e.data.id.slice(0, 40));
  });
})();
