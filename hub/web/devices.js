"use strict";
// ---------------------------------------------------------------------------
// Профили устройств (26.11.2026): iPad, Samsung Galaxy A17, Poco M6 Pro. Интерфейс один (web/ и /app), отличается только
// подгонка: скрипт ставит на <html> data-device (ipad | a17 | pocom6 | phone) и data-form (tablet | phone), стили — devices.css.
// Подключается в <head> без defer: метка нужна до первой отрисовки. Без метки (компьютер, незнакомый планшет) ничего не меняется.
// Модель Android Chrome в User-Agent не пишет; её отдаёт userAgentData (только по HTTPS), ответ приходит чуть позже и
// запоминается в этом браузере. Выбрать профиль вручную: Настройки → Интерфейс или адрес с ?device=ipad|a17|pocom6|phone|off|auto.
// ---------------------------------------------------------------------------
const Devices = {
  KEY: "bf.device", SEEN: "bf.device.model",
  NAMES: { ipad: "iPad", a17: "Samsung Galaxy A17", pocom6: "Poco M6 Pro", phone: "Другой телефон" },
  // Коды моделей: A17 — SM-A175*/SM-A176*; Poco M6 Pro — 2312FPCA6* (4G) и 23076PC4B* (5G)
  MODELS: [[/^SM-A17[56]/i, "a17"], [/^(2312FPCA6|23076PC4B)/i, "pocom6"]],

  store(key, value) { try { value === undefined || value === "" ? localStorage.removeItem(key) : localStorage.setItem(key, value); } catch (e) {} },
  load(key) { try { return localStorage.getItem(key) || ""; } catch (e) { return ""; } },
  byModel(model) { const hit = this.MODELS.find(([re]) => re.test(String(model || ""))); return hit ? hit[1] : ""; },

  isIPad() { const ua = navigator.userAgent || ""; return /iPad/.test(ua) || (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1); },
  isPhone() {
    const ua = navigator.userAgent || "";
    // Планшет на Android в портрете шире 600 px: ему профиль телефона не нужен
    return (/iPhone|Android.*Mobile/.test(ua) || (/Android/.test(ua) && Math.min(screen.width, screen.height) < 600));
  },
  chosen() { const v = this.load(this.KEY); return v === "off" || this.NAMES[v] ? v : ""; },
  detect() {
    const manual = this.chosen();
    if (manual) return manual === "off" ? "" : manual;
    if (this.isIPad()) return "ipad";
    if (!this.isPhone()) return "";
    return this.byModel((/Android [\d.]+; ([^;)]+)/.exec(navigator.userAgent) || [])[1]) || this.load(this.SEEN) || "phone";
  },
  apply(id) {
    const root = document.documentElement;
    if (!id) { delete root.dataset.device; delete root.dataset.form; return; }
    root.dataset.device = id;
    root.dataset.form = id === "ipad" ? "tablet" : "phone";
  },
  set(value) { this.store(this.KEY, value === "auto" ? "" : value); this.apply(this.detect()); },
  init() {
    const asked = new URLSearchParams(location.search).get("device");
    if (asked) this.store(this.KEY, asked === "auto" ? "" : asked);
    this.apply(this.detect());
    const ua = navigator.userAgentData;
    if (this.isPhone() && ua && ua.getHighEntropyValues) {
      ua.getHighEntropyValues(["model"]).then(v => { const id = this.byModel(v.model); this.store(this.SEEN, id); this.apply(this.detect()); }).catch(() => {});
    }
    document.addEventListener("DOMContentLoaded", () => {
      const sel = document.getElementById("uiDevice");
      if (!sel) return;
      sel.value = this.chosen() || "auto";
      const note = () => { const hint = document.getElementById("uiDeviceHint"); if (hint) { const now = document.documentElement.dataset.device; hint.textContent = now ? "Сейчас действует профиль: " + this.NAMES[now] : "Сейчас обычная раскладка"; } };
      sel.addEventListener("change", () => { this.set(sel.value); note(); });
      note();
    });
  },
};
Devices.init();
