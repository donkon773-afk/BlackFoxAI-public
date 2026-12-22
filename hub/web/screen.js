"use strict";
// «Живой экран»: мышь, касания и клавиатура прямо на изображении — общий слой для машин и окон программ.
// Отдаёт нейтральные события; перевод в формат сервера делает вызывающая сторона (vm.js, live.js).
const ScreenInput = {
  LONG_PRESS_MS: 550, DRAG_PX: 8, BATCH: 100,

  // Точка события в пикселях удалённого экрана.
  point(event, img, size) {
    const r = img.getBoundingClientRect();
    const w = Math.max(1, size.w), h = Math.max(1, size.h);
    const x = Math.round((Number(event.clientX) - r.left) * w / Math.max(1, r.width));
    const y = Math.round((Number(event.clientY) - r.top) * h / Math.max(1, r.height));
    return { x: Math.max(0, Math.min(w - 1, x)), y: Math.max(0, Math.min(h - 1, y)) };
  },
  button(n) { return n === 2 ? "right" : n === 1 ? "middle" : "left"; },
  mask(name) { return name === "right" ? 2 : name === "middle" ? 4 : 1; },

  // Очередь отправки: одна пачка в пути, соседние перемещения склеиваются.
  queue(emit, onError) {
    const q = { items: [], busy: false };
    q.push = (...events) => {
      for (const e of events) {
        const last = q.items[q.items.length - 1];
        if (e.t === "move" && last && last.t === "move" && last.buttons === e.buttons && !last.keep) {
          q.items[q.items.length - 1] = { ...e, dx: (last.dx || 0) + (e.dx || 0), dy: (last.dy || 0) + (e.dy || 0) };
        } else q.items.push(e);
      }
      return q.flush();
    };
    q.flush = async () => {
      if (q.busy || !q.items.length) return;
      q.busy = true;
      try {
        while (q.items.length) await emit(q.items.splice(0, ScreenInput.BATCH));
      } catch (err) {
        q.items.length = 0;                     // после отказа не досылаем «хвост» вслепую
        if (onError) onError(err);
      } finally { q.busy = false; }
    };
    return q;
  },

  // opts: surface(e) → <img> или null; keyboard(e) → true, если нажатие адресовано экрану; size(img) → {w,h};
  // emit(events) → Promise; batchDrag() — копить перетаскивание до отпускания; hover() — слать движение без кнопок;
  // relative() — мышь только смещениями; onError(err).
  create(opts) {
    const q = this.queue(opts.emit, opts.onError);
    const state = { buttons: 0, held: [], touch: null, timer: 0, keys: new Set(), last: null, lastMove: 0, img: null };
    const batch = () => !!(opts.batchDrag && opts.batchDrag());
    const relative = () => !!(opts.relative && opts.relative());
    const send = (event) => {
      if (!batch()) return q.push(event);
      // Окна с прямым вводом отпускают кнопку после каждого запроса: нажатие, путь и отпускание уходят одной пачкой.
      if (event.t === "down" || state.held.length) {
        if (event.t === "move" && state.held.length > ScreenInput.BATCH - 12) state.held.splice(2, 1);
        state.held.push(event.t === "move" ? { ...event, keep: true } : event);
        if (event.t === "up" && !state.buttons) { const all = state.held; state.held = []; return q.push(...all); }
        return;
      }
      return q.push(event);
    };
    const press = (point, button) => { state.buttons |= ScreenInput.mask(button); send({ t: "down", ...point, button, buttons: state.buttons }); };
    const release = (point, button) => { state.buttons &= ~ScreenInput.mask(button); send({ t: "up", ...point, button, buttons: state.buttons }); };
    const move = (point, extra) => send({ t: "move", ...point, button: "left", buttons: state.buttons, ...extra });
    const stopTimer = () => { clearTimeout(state.timer); state.timer = 0; };

    const handlers = {
      pointerdown(e) {
        const img = opts.surface(e);
        if (!img) return;
        e.preventDefault();
        state.img = img; state.active = true;
        const view = img.parentElement || img;
        if (view.focus) view.focus({ preventScroll: true });
        if (relative() && e.pointerType === "mouse" && view.requestPointerLock && document.pointerLockElement !== view) {
          view.requestPointerLock();           // первый щелчок только захватывает курсор (Esc — отпустить)
          return;
        }
        if (img.setPointerCapture && e.pointerId !== undefined) { try { img.setPointerCapture(e.pointerId); } catch (_) {} }
        const point = ScreenInput.point(e, img, opts.size(img));
        state.last = { point, x: e.clientX, y: e.clientY };
        if (e.pointerType === "touch") {
          state.touch = { point, x: e.clientX, y: e.clientY, drag: false, done: false };
          stopTimer();
          state.timer = setTimeout(() => {      // долгое касание — правая кнопка
            if (!state.touch || state.touch.drag) return;
            state.touch.done = true;
            press(state.touch.point, "right"); release(state.touch.point, "right");
          }, ScreenInput.LONG_PRESS_MS);
          return;
        }
        press(point, ScreenInput.button(e.button));
      },
      pointermove(e) {
        const img = opts.surface(e) || state.img;
        if (!img) return;
        const point = ScreenInput.point(e, img, opts.size(img));
        const locked = relative() && typeof document !== "undefined" && document.pointerLockElement;
        const delta = locked ? { dx: Math.round(e.movementX || 0), dy: Math.round(e.movementY || 0) }
          : relative() && state.last ? { dx: Math.round(point.x - state.last.point.x), dy: Math.round(point.y - state.last.point.y) } : {};
        if (e.pointerType === "touch") {
          const t = state.touch;
          if (!t || t.done) return;
          if (!t.drag && Math.hypot(e.clientX - t.x, e.clientY - t.y) < ScreenInput.DRAG_PX) return;
          if (!t.drag) { t.drag = true; stopTimer(); if (!relative()) press(t.point, "left"); }
          state.last = { point, x: e.clientX, y: e.clientY };
          move(point, delta);
          return;
        }
        if (!state.buttons && !locked && !(opts.hover && opts.hover())) { state.last = { point }; return; }
        const now = Date.now();
        state.last = { point, x: e.clientX, y: e.clientY };
        if (!state.buttons && now - state.lastMove < 40) return;
        state.lastMove = now;
        move(point, delta);
      },
      pointerup(e) {
        const img = opts.surface(e) || state.img;
        if (!img) return;
        const point = ScreenInput.point(e, img, opts.size(img));
        if (e.pointerType === "touch") {
          const t = state.touch;
          stopTimer(); state.touch = null;
          if (!t || t.done) return;
          if (t.drag) { if (state.buttons) release(point, "left"); return; }
          press(t.point, "left"); release(t.point, "left");
          return;
        }
        const button = ScreenInput.button(e.button);
        if (state.buttons & ScreenInput.mask(button)) release(point, button);
      },
      pointercancel() {
        stopTimer(); state.touch = null;
        if (state.buttons && state.last) release(state.last.point, "left");
        state.buttons = 0;
      },
      wheel(e) {
        const img = opts.surface(e);
        if (!img || !e.deltaY) return;
        e.preventDefault();
        send({ t: "wheel", ...ScreenInput.point(e, img, opts.size(img)), dir: e.deltaY > 0 ? 1 : -1, buttons: state.buttons });
      },
      contextmenu(e) { if (opts.surface(e)) e.preventDefault(); },
      keydown(e) {
        if (e.isComposing) return;
        e.preventDefault();
        if (e.code) state.keys.add(e.code);
        q.push({ t: "key", down: true, code: e.code || "", key: String(e.key || ""), repeat: !!e.repeat,
          ctrl: !!(e.ctrlKey || e.metaKey), shift: !!e.shiftKey, alt: !!e.altKey });
      },
      keyup(e) {
        e.preventDefault();
        state.keys.delete(e.code);
        q.push({ t: "key", down: false, code: e.code || "", key: String(e.key || ""),
          ctrl: !!(e.ctrlKey || e.metaKey), shift: !!e.shiftKey, alt: !!e.altKey });
      },
      // Уход фокуса: в удалённой системе не должно остаться «залипших» клавиш и кнопок.
      focusout(e) {
        if (state.active || (!state.keys.size && !state.buttons)) return;
        if (e && e.relatedTarget && e.currentTarget && e.currentTarget.contains && e.currentTarget.contains(e.relatedTarget)) return;
        state.keys.clear(); state.buttons = 0; state.held = []; state.touch = null; stopTimer();
        q.push({ t: "release" });
      },
    };
    // Клавиатура не зависит от фокуса страницы (её перерисовка фокус снимает): после щелчка по экрану клавиши идут
    // в программу, пока человек не щёлкнет мимо или не начнёт печатать в поле самого хаба.
    const typing = t => !!(t && (t.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName)));
    const keyboard = e => (state.active && !typing(e.target)) || opts.keyboard(e);
    const keydown = handlers.keydown, keyup = handlers.keyup;
    handlers.keydown = e => { if (keyboard(e)) keydown(e); };
    handlers.keyup = e => { if (keyboard(e)) keyup(e); };
    const outside = e => {
      if (!state.active || opts.surface(e)) return;
      state.active = false;
      if (state.keys.size || state.buttons) { state.keys.clear(); state.buttons = 0; state.held = []; q.push({ t: "release" }); }
    };
    return { handlers, queue: q, state,
      bind(target) {
        const doc = typeof document !== "undefined" && document.addEventListener ? document : null;
        this.bound = [];
        const add = (where, name, fn, options) => { where.addEventListener(name, fn, options); this.bound.push([where, name, fn, options]); };
        for (const [name, fn] of Object.entries(handlers)) {
          add(doc && (name === "keydown" || name === "keyup") ? doc : target, name, fn, name === "wheel" ? { passive: false } : undefined);
        }
        if (doc) add(doc, "pointerdown", outside, true);
        return this;
      },
      // Снять обработчики (перед повторной привязкой), иначе клавиши уходили бы дважды.
      unbind() {
        for (const [where, name, fn, options] of this.bound || []) if (where.removeEventListener) where.removeEventListener(name, fn, options);
        this.bound = []; state.active = false;
      } };
  },
};
globalThis.ScreenInput = ScreenInput;
if (typeof module !== "undefined") module.exports = ScreenInput;
