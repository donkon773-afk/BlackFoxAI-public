"use strict";

const Room = {
  id: "", revision: 0, editing: false, roster: "", choices: "",
  bind() {
    $("clRoomNew").onclick = () => CL.try(async () => {
      const button = $("clRoomNew");
      button.disabled = true;
      try {
        const { chat } = await CL.act("chat_create", { room: true });
        CL.data.chats.unshift(chat);
        $("clRoot").classList.remove("side-open");
        await CL.open(chat.id);
      } finally { button.disabled = false; }
    });
    $("roomAdd").onclick = () => {
      const key = $("roomModel").value;
      if (key) {
        const [engine, model] = JSON.parse(key);
        this.change({ engine, model });
      }
    };
    $("roomModel").onfocus = () => CL.try(async () => {
      const { models } = await CL.act("models");
      CL.data.models = models;
      if (CL.chat?.room) this.menu(CL.chat.participants);
    });
    const remove = e => {
      const node = e.target.closest("[data-member]");
      if (!node || (e.type === "keydown" && !["Enter", " "].includes(e.key))) return;
      e.preventDefault();
      this.change({ remove: node.dataset.member });
    };
    $("roomMap").onclick = remove;
    $("roomMap").onkeydown = remove;
  },
  async change(fields) {
    if (this.editing || !CL.chat?.room) return;
    const id = CL.chat.id;
    this.editing = true;
    $("roomAdd").disabled = true;
    $("roomPanel").setAttribute("aria-busy", "true");
    let updated = false;
    try {
      const { chat } = await CL.act("room_member", { chat_id: id, ...fields });
      if (CL.chat?.id !== id) return;
      this.revision++;
      CL.chat = chat;
      updated = true;
    } catch (e) { CL.toast(e.message, "err"); }
    finally {
      this.editing = false;
      $("roomPanel").removeAttribute("aria-busy");
      if (CL.chat?.id === id) this.render(CL.chat);
    }
    if (updated) CL.poll();
  },
  menu(seats) {
    const select = $("roomModel"), models = CL.models();
    const options = models.map(m => m.ready && !seats.some(s => s.engine === m.engine && s.model === m.model)
      ? `<option value="${esc(JSON.stringify([m.engine, m.model]))}">${esc(m.name)}</option>` : "").join("");
    if (options !== this.choices || !select.options.length) {
      const previous = select.value;
      this.choices = options;
      select.innerHTML = options || '<option value="">Нет доступных моделей</option>';
      if ([...select.options].some(o => o.value === previous)) select.value = previous;
    }
    select.disabled = seats.length >= 6;
    $("roomAdd").disabled = this.editing || !options || seats.length >= 6;
  },
  render(chat, state = {}) {
    const panel = $("roomPanel"), map = $("roomMap");
    panel.hidden = !chat?.room;
    $("clRoot").classList.toggle("in-room", !panel.hidden);
    if (panel.hidden) { this.id = ""; return; }
    const seats = chat.participants;
    if (this.id !== chat.id) {
      this.id = chat.id; this.roster = ""; map.replaceChildren();
    }
    this.menu(seats);
    const signature = JSON.stringify(seats.map(s => [s.id, s.name]));
    if (this.roster !== signature) {
      this.draw(map, chat);
      this.roster = signature;
    }
    map.querySelectorAll("[data-member]").forEach(el => {
      const active = state.running && ["think", "tool"].includes(state.seats?.[el.dataset.member]);
      el.classList.toggle("speaking", !!active);
    });
    map.querySelectorAll("[data-edge]").forEach(el => {
      el.classList.toggle("signal", !!state.running && state.flows?.[el.dataset.edge] === "signal");
    });
  },
  draw(map, chat) {
    const seats = chat.participants, width = Math.max(320, seats.length * 132);
    const previous = new Map([...map.querySelectorAll("[data-member]")].map(n => [n.dataset.member, n]));
    const points = new Map(seats.map((s, i) => [s.id, { x: width * (i + .5) / seats.length, y: 58 }]));
    const edges = [...chat.links, ...chat.loops].map(([a, b]) => {
      const p = points.get(a), q = points.get(b), mid = (p.x + q.x) / 2;
      const bend = p.x < q.x ? 4 : 106;
      return `<path data-edge="${a}&gt;${b}" d="M${p.x} 58 Q${mid} ${bend} ${q.x} 58"/>`;
    }).join("");
    const nodes = seats.map(s => {
      const name = esc(s.name), label = esc("Убрать " + s.name);
      return `<g data-member="${s.id}" class="${previous.has(s.id) ? "" : "arriving"}" role="button" tabindex="0" aria-label="${label}" transform="translate(${points.get(s.id).x} 58)">
        <title>${label}</title><circle class="room-hit" r="26"/><path class="room-den" d="${Syn.dendrites(16, s.id)}"/>
        <circle class="room-body" r="15"/><circle class="room-core" r="5"/>
        <text class="room-minus" x="18" y="-14">−</text><text y="42">${esc(Syn.short(s.name, 19))}</text></g>`;
    }).join("");
    map.innerHTML = seats.length || previous.size ? `<svg viewBox="0 0 ${width} 110" style="min-width:${width}px" aria-label="Связи моделей">${edges}${nodes}</svg>`
      : "<p>Добавьте две модели, чтобы начать разговор.</p>";
    for (const [id, old] of previous) {
      if (points.has(id)) continue;
      old.removeAttribute("data-member"); old.removeAttribute("tabindex"); old.removeAttribute("role");
      old.setAttribute("aria-hidden", "true"); old.setAttribute("class", "departing");
      map.firstElementChild.append(old);
      setTimeout(() => old.remove(), 240);
    }
  }
};
