"use strict";
// ---------------------------------------------------------------------------
// «Чат ИИ» → голос (18.11.2026): 🎙 диктовка в поле ввода и 🔊 чтение ответа вслух. Web Speech API браузера —
// как StudioVoice Студии: распознавание Chrome и Edge идёт через сервис браузера (Google/Microsoft), хаб звук не получает.
// Удержание кнопки или Ctrl+Пробел — режим «сказал и отправил»: после паузы сообщение уходит само.
// Настройки — settings.voice Студии: язык, голос, скорость.
// ---------------------------------------------------------------------------
const Voice = {
  rec: null, on: false, sendAfter: false, base: "", timer: 0,
  supported() { return !!(window.SpeechRecognition || window.webkitSpeechRecognition); },
  settings() { return (CL.data && CL.data.settings && CL.data.settings.voice) || { lang: "ru-RU", rate: 1, name: "" }; },
  init() {
    const b = $("clMic");
    if (!b) return;
    if (!this.supported()) { b.title = "Голосовой ввод: браузер не поддерживает распознавание речи (нужен Chrome или Edge)"; b.disabled = true; return; }
    let hold = 0;
    b.addEventListener("pointerdown", () => { hold = setTimeout(() => { hold = 0; this.start(true); }, 450); });
    b.addEventListener("pointerup", () => { if (hold) { clearTimeout(hold); hold = 0; this.on ? this.stop() : this.start(false); } });
    b.addEventListener("pointerleave", () => { if (hold) { clearTimeout(hold); hold = 0; } });
    document.addEventListener("keydown", e => { if (e.ctrlKey && e.code === "Space") { e.preventDefault(); this.on ? this.stop() : this.start(true); } });
    this.mark();
  },
  start(sendAfter) {
    const R = window.SpeechRecognition || window.webkitSpeechRecognition, ta = $("clText");
    this.rec = new R();
    Object.assign(this.rec, { lang: this.settings().lang || "ru-RU", continuous: !sendAfter, interimResults: true, maxAlternatives: 1 });
    this.sendAfter = sendAfter; this.base = ta.value ? ta.value.replace(/\s*$/, " ") : ""; this.on = true; this.mark();
    this.rec.onresult = e => {
      let fin = "", mid = "";
      for (let i = 0; i < e.results.length; i++) (e.results[i].isFinal ? (fin += e.results[i][0].transcript) : (mid += e.results[i][0].transcript));
      ta.value = this.base + fin + mid; ta.dispatchEvent(new Event("input"));
    };
    this.rec.onerror = e => { if (e.error !== "no-speech" && e.error !== "aborted") CL.toast("Голос: " + ({ "not-allowed": "нет доступа к микрофону", network: "нет связи с сервисом распознавания" }[e.error] || e.error), "err"); };
    this.rec.onend = () => {
      const send = this.sendAfter && this.on && $("clText").value.trim();
      this.on = false; this.mark();
      if (send) CL.send();
    };
    try { this.rec.start(); } catch (e) { this.on = false; this.mark(); CL.toast("Голос: " + e.message, "err"); }
  },
  stop() { this.sendAfter = false; if (this.rec) this.rec.stop(); this.on = false; this.mark(); },
  mark() {
    const b = $("clMic"); if (!b) return;
    b.classList.toggle("on", this.on); b.textContent = this.on ? "⏺" : "🎙";
    b.title = this.on ? (this.sendAfter ? "Говорите — после паузы сообщение уйдёт само" : "Идёт диктовка — нажмите, чтобы остановить") : "Голосовой ввод: нажать — диктовка, удержать или Ctrl+Пробел — сказать и отправить";
  },
  speak(text) {
    if (!window.speechSynthesis) return CL.toast("Браузер не умеет читать вслух", "err");
    speechSynthesis.cancel();
    const clean = String(text).replace(/```[\s\S]*?```/g, " (код) ").replace(/<bf-artifact[\s\S]*?<\/bf-artifact>/g, " (артефакт) ").replace(/[#*_`>|]/g, "").slice(0, 4000);
    const u = new SpeechSynthesisUtterance(clean), s = this.settings();
    u.lang = s.lang || "ru-RU"; u.rate = Number(s.rate) || 1;
    const voice = speechSynthesis.getVoices().find(v => v.name === s.name) || speechSynthesis.getVoices().find(v => v.lang === u.lang);
    if (voice) u.voice = voice;
    speechSynthesis.speak(u);
  },
};
