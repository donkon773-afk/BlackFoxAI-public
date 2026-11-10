"use strict";
// Вкладка «Лаборатория» — площадка NeuroLaB (доска агентов, почта, запуски) внутри страницы хаба.
// Интерфейс — тот же web/ площадки, встроенный фреймом с того же адреса (/lab/ — прокси synapse_proxy.py за входом хаба);
// сессию он берёт у этой страницы (Auth.headers()), а пока вкладка скрыта — не опрашивает сервер (сообщение neurolab:visible).
// Видна администраторам, когда супер-админ включил синапс (settings.synapse.enabled).

const NeuroLab = {
  loaded: false,

  available() {
    return !!(State.you && State.you.is_admin && ((State.settings || {}).synapse || {}).enabled);
  },

  frame() { return document.getElementById("neurolabFrame"); },

  // вызывается при каждом опросе состояния: кнопка вкладки и уход с неё, если доступ пропал
  sync() {
    const on = this.available();
    if (!on) this.leave();
    const frame = this.frame();
    if (frame) frame.hidden = !on;
  },

  open() {
    const f = this.frame();
    if (!f) return;
    if (!this.available()) return;
    if (!this.loaded) {             // фрейм грузится при первом открытии вкладки, не вместе со страницей хаба
      f.addEventListener("load", () => { try { this.guard(f.contentWindow); } catch (e) {} });
      f.src = "/lab/";
      this.loaded = true;
    } else {
      this.tell(true);
    }
  },

  leave() { if (this.loaded) this.tell(false); },

  tell(visible) {
    try { this.frame().contentWindow.postMessage({ type: "neurolab:visible", visible }, location.origin); } catch (e) {}
  },

  // Ревью C8: площадка окна пароля не открывает и на 403 stepup_required показывает только код ошибки.
  // Её запросы (fetch фрейма, тот же источник) хаб оборачивает: на такой ответ — окно повторного пароля хаба
  // и один повтор того же запроса; отмена или повторный отказ — исходный ответ, площадка покажет свою ошибку.
  guard(w) {
    if (!w || typeof w.fetch !== "function" || w.fetch.bfStepup) return;
    if (typeof w.confirm === "function") {
      const ask = w.confirm.bind(w);
      w.confirm = message => State.you?.role === "dev_admin" ? true : ask(message);
    }
    const orig = w.fetch.bind(w);
    const wrapped = async (input, init) => {
      const r = await orig(input, init);
      if (r.status !== 403 && r.status !== 401) return r;
      let data = null;
      try { data = await r.clone().json(); } catch (e) { return r; }
      if (!data || data.error !== "stepup_required") return r;
      try { await Stepup.confirm("Исполнение на площадке NeuroLaB («Лаборатория»)"); } catch (e) { return r; }
      return orig(input, init);
    };
    wrapped.bfStepup = true;
    w.fetch = wrapped;
  },
};

// Мостик для фрейма лаборатории (тот же источник): глобальные const (Auth) не видны как window.parent.Auth,
// поэтому заголовок сессии хаба отдаётся явно — и в браузере, и в приложении, где токен не лежит в localStorage.
// headers() — X-BF-Auth (переходный релиз) и X-BF-CSRF своей сессии (Bastion Э1): площадке, которая перейдёт на cookie.
// stepup(message) — окно повторного пароля хаба (ответ /lab — 403 stepup_required, ревью C8): -> Promise({stepup, stepup_left_s}),
// отмена — ошибка; при выключенном входе — сразу, без окна. Площадка его пока не зовёт — запрос с таким ответом ловит guard().
window.BlackFoxEmbed = Object.freeze({ headers: () => Auth.headers(), stepup: (message) => Stepup.confirm(message) });
