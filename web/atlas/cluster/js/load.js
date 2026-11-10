
Atlas.mod('load', () => {
  const A = Atlas, D = window.BFX;
  const cvSpeed = A.$('#load-speed'), cvGantt = A.$('#load-gantt');
  if (!cvSpeed || !cvGantt || !D) return;
  const RAM = 16, BPW = 4.85;
  const expChk = A.$('#load-exp'), modSel = A.$('#load-mod');
  D.NODES.forEach(n => modSel.append(A.el('option', { value: n.id, text: n.name })));
  modSel.value = 'pc';
  const nR = A.range('load-n', v => A.int(v) + ' ток.', () => update());
  const cR = A.range('load-c', v => A.int(v) + ' ток.', () => update());
  let mode = 'all';

  const speedOf = n => {
    const c = D.nodeClass(n.vram, RAM, n.unified);
    const e = D.estimate(n.p, BPW, c.ctx, n.vram, RAM, n.bw, n.unified);
    return { tok: e.tok, ctx: c.ctx, e };
  };
  const SP = {};
  D.NODES.forEach(n => { SP[n.id] = speedOf(n); });
  const active = () => D.NODES.filter(n => n.enabled || (n.experimental && expChk.checked)).map(n => n.id);

  
  const speed = A.canvas(cvSpeed, () => {
    const { ctx, w, h } = speed, C = A.C;
    ctx.clearRect(0, 0, w, h);
    const max = 70;
    const P = A.plot(ctx, { w, h, xmin: 0, xmax: max, ymin: 0, ymax: 1, pad: { l: 150, r: 20, t: 6, b: 30 },
      xticks: [0, 10, 20, 30, 40, 50, 60, 70], xgrid: true, xfmt: v => v + '' });
    const rows = D.NODES.length, rh = P.h / rows;
    D.NODES.forEach((n, i) => {
      const y = P.y0 + i * rh + rh / 2;
      const s = SP[n.id];
      const on = n.enabled || (n.experimental && expChk.checked);
      A.text(ctx, n.name, P.x0 - 10, y - 3, { align: 'right', weight: 600, size: 12.5, color: on ? C.ink : C.faint });
      A.text(ctx, `${n.model} · ${n.unified ? '~' : ''}${n.bw} ГБ/с`, P.x0 - 10, y + 12, { align: 'right', size: 11, color: C.muted });
      const bw = P.X(Math.min(max, s.tok)) - P.x0;
      ctx.fillStyle = A.alpha(on ? C.hw : C.faint, on ? 0.85 : 0.35);
      ctx.fillRect(P.x0, y - 9, bw, 18);
      A.text(ctx, '≈ ' + A.fmt(s.tok, 0) + ' ток/с', P.x0 + bw + 6, y + 4, { size: 12, weight: 600, mono: true, color: on ? C.ink : C.faint });
      const m = n.id === 'pc' ? D.MEASURED.pc_q9 : n.id === 'mac' ? D.MEASURED.mac_g12 : null;
      if (m) {
        const x1 = P.X(m.lo), x2 = P.X(m.hi);
        ctx.strokeStyle = C.ink; ctx.lineWidth = 2;
        ctx.beginPath(); ctx.moveTo(x1, y + 14); ctx.lineTo(x2, y + 14); ctx.moveTo(x1, y + 10); ctx.lineTo(x1, y + 18); ctx.moveTo(x2, y + 10); ctx.lineTo(x2, y + 18); ctx.stroke();
        
        const xr = P.X(m.rate);
        ctx.fillStyle = C.ink; ctx.beginPath(); ctx.moveTo(xr, y + 8); ctx.lineTo(xr + 6, y + 14); ctx.lineTo(xr, y + 20); ctx.lineTo(xr - 6, y + 14); ctx.closePath(); ctx.fill();
      }
      if (n.id === 'pc') {
        
        const g = D.CLEAN.rows.filter(r => r[1] === 'GBNF'), v = g.reduce((s, r) => s + r[5], 0) / g.length;
        A.dot(ctx, P.X(v), y + 14, 6, C.surface, C.ink, 2.5);
      }
    });
    A.text(ctx, 'токенов в секунду', P.x0 + P.w / 2, h - 4, { align: 'center', size: 11, color: C.muted });
  });

  
  const MEAS = [['pc', D.MEASURED.pc_q9], ['mac', D.MEASURED.mac_g12]];
  const fitBody = A.$('#load-fit'), kindBody = A.$('#load-kinds');
  if (fitBody) MEAS.forEach(([id, m]) => {
    const n = D.node(id);
    fitBody.append(A.el('tr', null,
      A.el('td', null, A.el('b', { text: `${n.short} · ${n.model}` }), A.el('br'), A.el('span', { class: 'small muted', text: m.build })),
      A.el('td', { class: 'num', text: A.fmt(m.fixed, 2) + ' с' }),
      A.el('td', { class: 'num', text: A.fix(m.rate, 1) + ' ток/с' }),
      A.el('td', { class: 'num', text: A.fmt(SP[id].tok, 1) + ' ток/с' }),
      A.el('td', { class: 'small', text: `${m.tok}; R² = ${A.fmt(m.r2, 3)}` })));
  });
  if (kindBody) MEAS.forEach(([id, m]) => m.kinds.forEach(([k, tok, sec]) => {
    kindBody.append(A.el('tr', null, A.el('td', { text: k }), A.el('td', { text: D.node(id).short }),
      A.el('td', { class: 'num', text: A.fmt(tok, 1) }),
      A.el('td', { class: 'num', text: A.fix(sec, 2) + ' с' }),
      A.el('td', { class: 'num', text: A.fix(m.fixed + tok / m.rate, 2) + ' с' }),
      A.el('td', { class: 'num', text: A.fix(tok / SP[id].tok, 2) + ' с' })));
  }));

  const cleanBody = A.$('#load-clean');
  if (cleanBody) D.CLEAN.rows.forEach(([k, g, p, n, ttft, tps, wall]) => cleanBody.append(A.el('tr', null,
    A.el('td', { text: k }), A.el('td', { text: g }), A.el('td', { class: 'num', text: A.int(p) }), A.el('td', { class: 'num', text: A.fmt(n, 1) }),
    A.el('td', { class: 'num', text: A.fix(ttft, 2) + ' с' }), A.el('td', { class: 'num', text: A.fix(tps, 1) + ' ток/с' }), A.el('td', { class: 'num', text: A.fix(wall, 2) + ' с' }))));

  
  const PH = { draft: ['inf', 'черновик / ответ'], stage: ['inf', 'этап'], crit: ['base', 'замечания прозой'], aml: ['mem', 'строки AML'], syn: ['srv', 'итог модератора'] };
  const plan = () => {
    const N = nR(), Nc = cR(), ns = active(), mod = modSel.value;
    const bars = [];
    const tk = id => SP[id].tok;
    if (mode === 'all') ns.forEach(id => bars.push({ id, s: 0, e: N / tk(id), ph: 'draft' }));
    if (mode === 'pipeline') {
      let t0 = 0;
      D.PIPELINE.forEach((id, i) => { const d = N / tk(id); bars.push({ id, s: t0, e: t0 + d, ph: 'stage', lab: 'этап ' + (i + 1) }); t0 += d; });
    }
    if (mode === 'council' || mode === 'lab') {
      let t1 = 0;
      ns.forEach(id => { const d = N / tk(id); bars.push({ id, s: 0, e: d, ph: 'draft' }); t1 = Math.max(t1, d); });
      let t2 = t1;
      ns.forEach(id => { const d = Nc / tk(id); bars.push({ id, s: t1, e: t1 + d, ph: mode === 'lab' ? 'aml' : 'crit' }); t2 = Math.max(t2, t1 + d); });
      bars.push({ id: mod, s: t2, e: t2 + N / tk(mod), ph: 'syn' });
    }
    const total = bars.reduce((m, b) => Math.max(m, b.e), 0);
    return { bars, total, N, Nc, ns };
  };
  const gantt = A.canvas(cvGantt, () => {
    const { ctx, w, h } = gantt, C = A.C;
    ctx.clearRect(0, 0, w, h);
    const { bars, total } = plan();
    const xmax = Math.max(10, Math.ceil(total * 1.12 / 10) * 10);
    const step = xmax <= 60 ? 10 : xmax <= 150 ? 20 : xmax <= 300 ? 50 : 100;
    const ticks = []; for (let v = 0; v <= xmax; v += step) ticks.push(v);
    const P = A.plot(ctx, { w, h, xmin: 0, xmax, ymin: 0, ymax: 1, pad: { l: 110, r: 16, t: 26, b: 30 }, xticks: ticks, xgrid: true, xfmt: v => v + ' с' });
    const rows = D.NODES.length, rh = P.h / rows;
    D.NODES.forEach((n, i) => {
      const y = P.y0 + i * rh + rh / 2;
      const on = n.enabled || (n.experimental && expChk.checked);
      A.text(ctx, n.short, P.x0 - 10, y + 4, { align: 'right', weight: 600, size: 12.5, color: on ? C.ink : C.faint });
    });
    bars.forEach(b => {
      const i = D.NODES.findIndex(n => n.id === b.id);
      const y = P.y0 + i * rh + rh / 2;
      const x1 = P.X(b.s), x2 = P.X(b.e);
      const col = C[PH[b.ph][0]];
      ctx.fillStyle = A.alpha(col, 0.85);
      ctx.fillRect(x1, y - 11, Math.max(2, x2 - x1 - 2), 22);
      const lab = b.lab || A.fmt(b.e - b.s, 1) + ' с';
      if (x2 - x1 > ctx.measureText(lab).width + 14) A.text(ctx, lab, x1 + 6, y + 4, { size: 11.5, weight: 600, color: '#fff' });
    });
    ctx.strokeStyle = C.bad; ctx.lineWidth = 2; ctx.setLineDash([5, 4]);
    const xt = P.X(total);
    ctx.beginPath(); ctx.moveTo(xt, P.y0); ctx.lineTo(xt, P.y0 + P.h); ctx.stroke(); ctx.setLineDash([]);
    A.text(ctx, 'готово ≈ ' + A.fmt(total, 1) + ' с', xt, P.y0 - 8, { size: 12, weight: 700, color: C.bad, align: xt > w - 90 ? 'right' : 'center' });
  });

  const legend = A.$('#load-legend'), out = A.$('#load-out');
  let lastMode = '';
  const update = () => {
    if (mode !== lastMode) {
      if (mode === 'lab') cR.set(121);
      if (mode === 'council') cR.set(517);
      lastMode = mode;
    }
    const { bars, total, N, Nc, ns } = plan();
    A.$('#load-c-row').style.display = (mode === 'council' || mode === 'lab') ? '' : 'none';
    A.$('#load-mod-row').style.display = (mode === 'council' || mode === 'lab') ? '' : 'none';
    const used = [...new Set(bars.map(b => b.ph))];
    A.clear(legend);
    used.forEach(p => legend.append(A.el('span', { style: `--c:var(--${PH[p][0]})` }, A.el('i'), PH[p][1])));
    
    let slow = null;
    if (mode === 'pipeline') {
      const per = {}; bars.forEach(b => { per[b.id] = (per[b.id] || 0) + (b.e - b.s); });
      slow = Object.entries(per).sort((a, b) => b[1] - a[1])[0];
      out.textContent = `Конвейер: ${D.PIPELINE.length} этапа по ${A.int(N)} токенов, суммарно ≈ ${A.fmt(total, 1)} с. Дольше всего занят «${D.node(slow[0]).short}»: ${A.fmt(slow[1], 1)} с. На нём ${D.PIPELINE.filter(x => x === slow[0]).length === 2 ? 'два этапа подряд' : 'один этап'}. Оценка не учитывает, что каждый следующий этап читает всё больше контекста: prefill растёт от этапа к этапу.`;
    } else {
      const drafts = bars.filter(b => b.ph === 'draft');
      const s = drafts.sort((a, b) => b.e - a.e)[0];
      const fast = drafts[drafts.length - 1];
      const wait = s && fast ? s.e - fast.e : 0;
      out.textContent = (mode === 'all'
        ? `Все узлы отвечают параллельно. Полный результат ≈ ${A.fmt(total, 1)} с определяет самый медленный — «${D.node(s.id).short}». Самый быстрый освободится на ${A.fmt(wait, 1)} с раньше и будет ждать.`
        : `Черновики ждут самого медленного участника («${D.node(s.id).short}», ${A.fmt(s.e, 1)} с). Потом раунд замечаний: ${A.int(Nc)} ток. на участника ${mode === 'lab' ? 'строками AML' : 'прозой'}. Потом итог на модераторе «${D.node(modSel.value).short}». Всего ≈ ${A.fmt(total, 1)} с.`)
        + (ns.includes('x1650') ? ' Экспериментальный узел включён: посмотрите, как он меняет общее время.' : '');
    }
    speed.redraw(); gantt.redraw();
    net();
  };

  
  const linkSel = A.$('#load-link'), netOut = A.$('#load-net');
  const net = () => {
    const N = nR(), mbps = parseFloat(linkSel.value);
    const bytes = N * 200;
    const sec = bytes * 8 / (mbps * 1e6);
    const gen = N / Math.min(...active().map(id => SP[id].tok));
    netOut.textContent = `Стрим ${A.int(N)} токенов ≈ ${A.fmt(bytes / 1024, 0)} КБ, даже с запасом на обёртку каждого токена в JSON (около 200 байт на фрагмент). При ${mbps} Мбит/с это ${A.fmt(sec * 1000, 0)} мс. Генерация на самом медленном узле займёт ≈ ${A.fmt(gen, 0)} с — в ${A.int(gen / sec)} раз дольше. Текст не упирается в сеть; в сеть упираются только большие файлы и скачивание моделей.`;
  };
  linkSel.addEventListener('change', net);

  const modeBtns = A.$$('#load-modes .chip');
  modeBtns.forEach(b => b.addEventListener('click', () => { A.pressGroup(modeBtns, b); mode = b.dataset.m; update(); }));
  expChk.addEventListener('change', update);
  modSel.addEventListener('change', update);
  update();
});
