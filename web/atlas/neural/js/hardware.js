/* Железо: устройства, виртуальный стенд, roofline, трубы памяти, параллелизм, квантизация, LoRA. */

/* Устройства: mem — ГБ (2³⁰), bw — ГБ/с (10⁹), tf — плотные FP16/BF16 TFLOPS, host — ОЗУ ПК и её пропускная способность. */
Atlas.DEVICES = [
  { id: 'rtx3060', n: 'RTX 3060 12 ГБ', mem: 12, bw: 360, tf: 25, kind: 'gpu', host: 32, hbw: 45 },
  { id: 'rtx3090', n: 'RTX 3090 24 ГБ', mem: 24, bw: 936, tf: 71, kind: 'gpu', host: 64, hbw: 50 },
  { id: 'rtx4090', n: 'RTX 4090 24 ГБ', mem: 24, bw: 1008, tf: 165, kind: 'gpu', host: 64, hbw: 80 },
  { id: 'rtx5090', n: 'RTX 5090 32 ГБ', mem: 32, bw: 1792, tf: 210, kind: 'gpu', host: 64, hbw: 80, est: true },
  { id: 'm5pro24', n: 'Apple M5 Pro 24 ГБ', mem: 24, bw: 307, tf: 20, kind: 'apple', est: true },
  { id: 'm5pro64', n: 'Apple M5 Pro 64 ГБ', mem: 64, bw: 307, tf: 20, kind: 'apple', est: true },
  { id: 'm5max', n: 'Apple M5 Max 128 ГБ', mem: 128, bw: 614, tf: 40, kind: 'apple', est: true },
  { id: 'cpu', n: 'Только CPU, DDR5 64 ГБ', mem: 64, bw: 85, tf: 1.5, kind: 'cpu' },
  { id: 'h100', n: 'NVIDIA H100 SXM 80 ГБ', mem: 80, bw: 3350, tf: 989, kind: 'gpu', host: 1024, hbw: 200 },
  { id: 'h100x8', n: '8 × H100 (один сервер)', mem: 640, bw: 26800, tf: 7912, kind: 'gpu', host: 2048, hbw: 400, multi: true }
];
Atlas.devUsable = d => d.kind === 'apple' ? d.mem * 0.75 : d.mem;

Atlas.mod('hwcalc', () => {
  const A = Atlas;
  const modelSel = A.$('#hw-model'); if (!modelSel) return;
  const PRESETS = {
    l8: { n: 'Llama 3.1 8B', L: 32, D: 4096, H: 32, KV: 8, FF: 3.5, V: 128256 },
    l3b: { n: 'Llama 3.2 3B', L: 28, D: 3072, H: 24, KV: 8, FF: 8192 / 3072, V: 128256, tied: true },
    m7: { n: 'Mistral 7B', L: 32, D: 4096, H: 32, KV: 8, FF: 3.5, V: 32000 },
    q14: { n: 'Qwen2.5 14B', L: 48, D: 5120, H: 40, KV: 8, FF: 13824 / 5120, V: 152064 },
    l70: { n: 'Llama 3.1 70B', L: 80, D: 8192, H: 64, KV: 8, FF: 3.5, V: 128256 },
    l405: { n: 'Llama 3.1 405B', L: 126, D: 16384, H: 128, KV: 8, FF: 53248 / 16384, V: 128256 },
    custom: { n: 'Своя архитектура' }
  };
  Object.entries(PRESETS).forEach(([k, p]) => modelSel.append(A.el('option', { value: k, text: p.n })));
  const devSel = A.$('#hw-dev');
  A.DEVICES.forEach(d => devSel.append(A.el('option', { value: d.id, text: d.n })));
  A.$('#hw-FF').step = 'any';
  let V = 128256, tied = false;
  const g = {
    L: A.range('hw-L', v => String(v), () => custom()),
    D: A.range('hw-D', v => String(v), () => custom()),
    H: A.range('hw-H', v => String(v), () => custom()),
    KV: A.range('hw-KV', v => String(v), () => custom()),
    FF: A.range('hw-FF', v => A.fix(v, 2), () => custom()),
    T: A.range('hw-T', v => A.int(Math.pow(2, v)), () => calc()),
    B: A.range('hw-B', v => String(Math.pow(2, v)), () => calc())
  };
  const custom = () => { modelSel.value = 'custom'; calc(); };
  const setPreset = k => {
    const p = PRESETS[k]; if (!p.L) return;
    ['L', 'D', 'H', 'KV', 'FF'].forEach(x => g[x].set(p[x]));
    V = p.V; tied = !!p.tied;
  };
  modelSel.addEventListener('change', () => { setPreset(modelSel.value); calc(); });
  ['hw-dev', 'hw-mode', 'hw-prec', 'hw-kvp'].forEach(id => A.$('#' + id).addEventListener('change', () => calc()));

  const barSvg = A.$('#hw-bar');
  const SEG = [['w', 'Веса', 'mem'], ['kv', 'KV-cache', 'dec'], ['act', 'Активации', 'inf'], ['grad', 'Градиенты', 'train'], ['opt', 'Оптимизатор / LoRA', 'hw'], ['oh', 'Служебное', 'base']];
  const legend = A.$('#hw-legend');
  SEG.forEach(([, n, c]) => legend.append(A.el('span', { style: `--c:var(--${c})` }, A.el('i'), n)));

  let S = null;
  const calc = () => {
    const L = g.L(), D = g.D(), H = Math.max(1, g.H()), KV = Math.min(g.KV(), H), ffm = g.FF(), T = Math.pow(2, g.T()), B = Math.pow(2, g.B());
    const dh = D / H, FF = Math.round(D * ffm / 64) * 64;
    const dev = A.DEVICES.find(d => d.id === devSel.value), mode = A.$('#hw-mode').value;
    const prec = +A.$('#hw-prec').value, kvp = +A.$('#hw-kvp').value;
    const attnP = 2 * D * H * dh + 2 * D * KV * dh, mlpP = 3 * D * FF, layer = attnP + mlpP + 2 * D;
    const P = L * layer + V * D * (tied ? 1 : 2) + D;
    const GiB = A.GiB;
    const m = { w: 0, kv: 0, act: 0, grad: 0, opt: 0, oh: (dev.kind === 'apple' ? 1.5 : dev.kind === 'cpu' ? 0.5 : 0.8) * GiB };
    let loraP = 0;
    // обучение: входы слоёв (пересчёт остального) + один слой целиком + логиты FP32 для loss
    const actTrain = 2 * B * T * D * L + 34 * B * T * D + B * T * V * 4;
    if (mode === 'inf') {
      m.w = P * prec;
      m.kv = 2 * L * T * KV * dh * kvp * B;
      // prefill идёт порциями (chunked prefill): в работе не больше ~8192 токенов сразу
      m.act = Math.min(B * T, 8192) * (4 * D + 2 * FF) * 2 + B * V * 4;
    } else if (mode === 'full') {
      m.w = P * 2; m.grad = P * 2; m.opt = P * 12; m.act = actTrain;
    } else {
      loraP = L * 16 * ((D + H * dh) + 2 * (D + KV * dh) + (H * dh + D) + 2 * (D + FF) + (FF + D));
      m.w = P * prec; m.opt = loraP * 16; m.act = actTrain;
    }
    const total = m.w + m.kv + m.act + m.grad + m.opt + m.oh;
    const cap = A.devUsable(dev) * GiB;
    // скорость
    const eff = 0.7;
    let tps = NaN, ttft = NaN, bottleneck = '', verdict = 'good', vtxt = 'Помещается';
    const flopsDecode = 2 * P * B, compT = flopsDecode / (dev.tf * 1e12 * 0.6);
    // prefill: матричные умножения 2·P·T + attention с причинной маской ≈ 2·L·T²·D
    const prefillFlops = (2 * P * T + 2 * L * T * T * D) * B;
    // на каждый токен читаются все веса, кроме входной таблицы эмбеддингов (из неё — одна строка)
    const readW = m.w - (tied ? 0 : V * D * prec);
    const kvRead = m.kv / 2; // в среднем за генерацию читается половина заполненного кэша
    let frac = 1, offl = 0;
    if (mode === 'inf') {
      if (total <= cap) {
        const memT = (readW + kvRead) / (dev.bw * 1e9 * eff);
        const tStep = Math.max(memT, compT);
        tps = B / tStep;
        bottleneck = memT >= compT ? 'пропускная способность памяти' : 'вычисления';
        ttft = prefillFlops / (dev.tf * 1e12 * 0.5);
        if (total > cap * 0.9) { verdict = 'warn'; vtxt = 'Помещается впритык'; }
      } else if (dev.kind === 'gpu' && !dev.multi) {
        const gpuFree = cap - m.kv - m.act - m.oh;
        const hostCap = (dev.host || 32) * GiB * 0.85;
        frac = A.clamp(gpuFree / m.w, 0, 1);
        offl = (1 - frac) * m.w;
        if (offl > hostCap) { verdict = 'bad'; vtxt = 'Не поместится даже в ОЗУ'; }
        else {
          verdict = 'warn'; vtxt = `Частично: ${A.fmt(frac * 100, 0)}% весов в VRAM, остальное в ОЗУ`;
          // decode: выгруженные слои считает CPU, читая веса из ОЗУ
          const memT = (frac * readW + kvRead) / (dev.bw * 1e9 * eff) + (1 - frac) * readW / (dev.hbw * 1e9 * eff);
          tps = B / Math.max(memT, compT);
          bottleneck = 'оперативная память и CPU (выгруженные слои)';
          // prefill: llama.cpp считает все слои на GPU, подкачивая выгруженные веса по PCIe на каждую порцию из 512 токенов
          ttft = prefillFlops / (dev.tf * 1e12 * 0.5) + Math.ceil(T * B / 512) * offl / (32e9 * 0.8);
        }
      } else { verdict = 'bad'; vtxt = 'Не помещается'; }
    } else {
      if (total > cap) { verdict = 'bad'; vtxt = 'Не помещается'; }
      else if (total > cap * 0.9) { verdict = 'warn'; vtxt = 'Помещается впритык'; }
      // полное обучение: 6·P на токен; LoRA: 4·P (нет градиентов по замороженным весам) + attention
      const trainFlops = ((mode === 'full' ? 6 : 4) * P * T + 6 * L * T * T * D) * B;
      ttft = trainFlops / (dev.tf * 1e12 * 0.4);
      tps = verdict === 'bad' ? NaN : B * T / ttft;
      bottleneck = 'вычисления (Tensor Cores)';
    }
    S = { L, D, H, KV, dh, FF, T, B, P, prec, kvp, dev, mode, m, total, cap, tps, ttft, bottleneck, verdict, vtxt, loraP, layer, readW, prefillFlops, kvRead, compT, frac, offl };
    render();
    A.hwState = S;
    (A.hwListeners || []).forEach(f => f(S));
  };

  const render = () => {
    const s = S, stat = (k, v) => A.el('div', { class: 'stat' }, A.el('span', { text: k }), A.el('b', { text: v }));
    const st = A.clear(A.$('#hw-stats'));
    st.append(stat('Параметров', A.big(s.P)), stat('Всего памяти', A.gb(s.total)), stat('Доступно', A.gb(s.cap)));
    const tpsTxt = v => Number.isFinite(v) ? A.fmt(v, v < 10 ? 1 : 0) + ' ток/с' : '—';
    if (s.mode === 'inf') {
      if (s.B > 1) st.append(stat(`Генерация, всего на ${s.B} запросов`, tpsTxt(s.tps)), stat('На один запрос', tpsTxt(s.tps / s.B)));
      else st.append(stat('Генерация', tpsTxt(s.tps)));
      st.append(stat(`Prefill ${A.int(s.T)} ток.${s.B > 1 ? ' × ' + s.B : ''}`, Number.isFinite(s.ttft) ? A.dur(s.ttft) : '—'));
    }
    else st.append(stat('Скорость обучения', Number.isFinite(s.tps) ? A.big(s.tps) + ' ток/с' : '—'), stat('1 млрд токенов', Number.isFinite(s.tps) ? A.dur(1e9 / s.tps) : '—'));
    if (s.mode === 'lora') st.append(stat('Обучаемых (LoRA r=16)', A.big(s.loraP)));
    A.$('#hw-verdict').innerHTML = `<span class="pill ${s.verdict}">${s.vtxt}</span>`;
    // стек памяти
    A.clear(barSvg);
    const W = 600, maxV = Math.max(s.total, s.cap) * 1.05, X = v => v / maxV * W;
    let x = 0;
    SEG.forEach(([k, n, c]) => {
      const v = s.m[k]; if (!v) return;
      const w = X(v);
      const r = A.s('rect', { x, y: 18, width: Math.max(0.5, w), height: 34, style: `fill:var(--${c})` });
      A.tipOn(r, () => `${n}: ${A.gb(v)}`);
      barSvg.append(r);
      if (w > 48) barSvg.append(A.s('text', { x: x + w / 2, y: 40, 'text-anchor': 'middle', style: 'font-size:11.5px;fill:#fff;font-weight:600;pointer-events:none', text: A.gb(v, 1) }));
      x += w;
    });
    const cx = X(s.cap);
    barSvg.append(A.s('line', { x1: cx, y1: 8, x2: cx, y2: 62, style: 'stroke:var(--ink);stroke-width:2.5' }));
    barSvg.append(A.s('text', { x: Math.min(cx, W - 4), y: 78, 'text-anchor': cx > W - 140 ? 'end' : 'middle', style: 'font-size:12px;fill:var(--ink);font-weight:600', text: `${s.dev.n}: ${A.gb(s.cap, 0)}${s.dev.kind === 'apple' ? ' (≈75% единой памяти)' : ''}` }));
    // формулы
    const b = s.prec === 0.5625 ? '0,5625' : A.fmt(s.prec, 0);
    const F = [];
    const dhTxt = A.fmt(s.dh, 1);
    F.push(`Слой = 2·D·h·d<sub>h</sub> + 2·D·n<sub>kv</sub>·d<sub>h</sub> + 3·D·d<sub>ff</sub> + 2·D = ${A.big(s.layer)}; d<sub>h</sub> = ${dhTxt}, d<sub>ff</sub> = ${s.FF}`);
    F.push(`P = L·слой + |V|·D·${tied ? '1 (общая матрица входа и выхода)' : 2} + D = ${s.L}·${A.big(s.layer)} + … = <b>${A.big(s.P)}</b>`);
    if (s.mode === 'inf') {
      F.push(`Веса = P × ${b} байт = <b>${A.gb(s.m.w)}</b>`);
      F.push(`KV = 2 × ${s.L} × ${A.int(s.T)} × ${s.KV} × ${dhTxt} × ${s.kvp} Б × ${s.B} = <b>${A.gb(s.m.kv)}</b> (${A.fmt(2 * s.L * s.KV * s.dh * s.kvp / 1024, 0)} КБ на токен)`);
      if (Number.isFinite(s.tps)) {
        // объёмы в формулах скорости — в 10⁹ байт, как и ГБ/с: так строку можно пересчитать вручную
        const g9 = b => A.fmt(b / 1e9, 2), pc = f => A.fmt(f * 100, 0) + '%';
        const off = s.frac < 1, tV = (s.frac * s.readW + s.kvRead) / (s.dev.bw * 1e9 * 0.7);
        const vram = `(${off ? pc(s.frac) + ' × ' : ''}${g9(s.readW)} веса без входной таблицы эмбеддингов + ${g9(s.kvRead)} половина KV) ÷ (0,7 × ${A.int(s.dev.bw)} ГБ/с${off ? ' VRAM' : ''}) = ${A.dur(tV)}`;
        const ram = off ? ` + ${pc(1 - s.frac)} × ${g9(s.readW)} ÷ (0,7 × ${A.int(s.dev.hbw)} ГБ/с ОЗУ) = ${A.dur((1 - s.frac) * s.readW / (s.dev.hbw * 1e9 * 0.7))}` : '';
        F.push(`Decode: память = ${vram}${ram}; вычисления = 2·P·B ÷ (60% от ${A.fmt(s.dev.tf, 0)} TFLOPS) = ${A.dur(s.compT)}. Скорость = ${s.B} ÷ max(память, вычисления) ≈ <b>${A.fmt(s.tps, 1)} ток/с</b> · узкое место: ${s.bottleneck} <span class="muted">(объёмы — в 10⁹ байт)</span>`);
        const pcie = off ? ` + подкачка выгруженных весов по PCIe: ⌈T·B ÷ 512⌉ = ${Math.ceil(s.T * s.B / 512)} порций × ${g9(s.offl)} ÷ (0,8 × 32 ГБ/с) = ${A.dur(Math.ceil(s.T * s.B / 512) * s.offl / (32e9 * 0.8))}` : '';
        F.push(`Prefill ≈ (2·P·T + 2·L·T²·D)·B = ${A.sci(s.prefillFlops)} FLOP ÷ (50% от ${A.fmt(s.dev.tf, 0)} TFLOPS) = ${A.dur(s.prefillFlops / (s.dev.tf * 1e12 * 0.5))}${pcie} → <b>${A.dur(s.ttft)}</b>`);
      }
    } else if (s.mode === 'full') {
      F.push(`AdamW: 2 (веса BF16) + 2 (градиенты) + 12 (FP32 мастер-копия, m, v) = 16 байт × P = <b>${A.gb(16 * s.P)}</b> (выбор точности весов на полное обучение не влияет)`);
      F.push(`Активации с пересчётом ≈ 2·B·T·D·L + 34·B·T·D + логиты B·T·|V|·4 = <b>${A.gb(s.m.act)}</b>`);
      F.push(`Шаг ≈ (6·P·T + 6·L·T²·D)·B FLOP ÷ (40% пика)`);
    } else {
      F.push(`База заморожена: P × ${b} Б = ${A.gb(s.m.w)}; LoRA r=16 на 7 матриц слоя: ${A.big(s.loraP)} параметров × 16 Б = ${A.gb(s.m.opt)}`);
      F.push(`Активации ≈ 2·B·T·D·L + 34·B·T·D + логиты B·T·|V|·4 = <b>${A.gb(s.m.act)}</b>; шаг ≈ (4·P·T + 6·L·T²·D)·B FLOP`);
    }
    A.$('#hw-formulas').innerHTML = F.join('<br>');
    roof.redraw();
  };

  // roofline
  const roofCv = A.$('#hw-roof');
  const roof = A.canvas(roofCv, () => {
    const { ctx, w, h } = roof; if (!w || !S) return;
    const C = A.C, d = S.dev;
    ctx.clearRect(0, 0, w, h);
    const peak = d.tf, ymax = Math.pow(10, Math.ceil(Math.log10(peak * 1.5))), ymin = ymax / 1e4;
    const P = A.plot(ctx, { w, h, xmin: 0.1, xmax: 1e4, ymin, ymax, xlog: true, ylog: true,
      xticks: [0.1, 1, 10, 100, 1000, 10000], xfmt: v => A.fmt(v, 1), yticks: [ymin, ymin * 10, ymin * 100, ymin * 1000, ymax], yfmt: v => A.fmt(v, v < 1 ? 1 : 0), xgrid: true, pad: { l: 44, b: 24, t: 14 } });
    const roofY = I => Math.min(peak, I * d.bw / 1000);
    const pts = []; for (let e = -1; e <= 4; e += 0.02) { const I = Math.pow(10, e); pts.push([P.X(I), P.Y(Math.max(ymin, roofY(I)))]); }
    A.path(ctx, pts, C.hw, 3);
    const knee = peak * 1000 / d.bw;
    A.path(ctx, [[P.X(knee), P.Y(ymin)], [P.X(knee), P.Y(peak)]], C.muted, 1, [3, 3]);
    A.text(ctx, `перегиб ≈ ${A.fmt(knee, 0)} FLOP/байт`, P.X(knee) + 5, P.Y(ymin) - 6, { size: 11, color: C.muted, halo: C.surface });
    A.text(ctx, 'ось X: FLOP на байт памяти', P.x0 + 4, P.Y(ymin) - 6, { size: 10.5, color: C.faint, halo: C.surface });
    const bytesPer = S.prec;
    const marks = [
      ['decode, B=1', 2 / bytesPer, C.dec],
      [`decode, B=${Math.max(32, S.B)}`, 2 * Math.max(32, S.B) / bytesPer, C.mem],
      [`prefill, T=${A.int(Math.min(S.T, 4096))}`, Math.min(2 * Math.min(S.T, 4096) / bytesPer, 9000), C.inf]
    ];
    marks.forEach(([t, I, c], i) => {
      const y = roofY(I);
      A.dot(ctx, P.X(I), P.Y(y), 6, c, C.surface, 2);
      A.text(ctx, t, P.X(I) + (i === 2 ? -8 : 8), P.Y(y) + (i === 1 ? 16 : -9), { size: 11.5, weight: 600, color: c, align: i === 2 ? 'right' : 'left', halo: C.surface });
    });
    A.text(ctx, 'TFLOPS', P.x0 + 4, P.y0 - 2, { size: 11, color: C.muted });
    A.$('#hw-roofnote').textContent = `${d.n}: пик ${A.fmt(d.tf, 1)} TFLOPS${d.est ? ' (оценка)' : ''}, память ${A.int(d.bw)} ГБ/с${d.multi ? ' — суммарно на 8 GPU, при идеальном тензорном параллелизме' : ''}. Decode с одним запросом получает лишь ~${A.fmt(Math.min(100, roofY(2 / bytesPer) / d.tf * 100), 1)}% пиковой вычислительной мощности.`;
  });

  setPreset('l8');
  calc();
});

/* ================= Трубы памяти ================= */
Atlas.mod('pipes', () => {
  const A = Atlas;
  const svg = A.$('#pipes-svg'); if (!svg) return;
  let parts = [];
  const build = s => {
    const d = s ? s.dev : A.DEVICES[0], W = s ? s.m.w : 16e9;
    const isPC = d.kind === 'gpu';
    // узлы и пропускная способность связей между соседями (ГБ/с)
    const nodes = isPC ? ['SSD NVMe', 'RAM', 'VRAM', 'Кэш L2 / SRAM', 'Tensor Cores']
      : d.kind === 'apple' ? ['SSD', 'Единая память', 'Кэш / SRAM', 'GPU + нейроускорители'] : ['SSD NVMe', 'RAM DDR5', 'Кэш CPU', 'Ядра CPU'];
    const links = isPC ? [[7, 'NVMe'], [32, 'PCIe 4.0 ×16'], [d.bw, 'шина VRAM'], [d.bw * 6, '≈ кэш']]
      : d.kind === 'apple' ? [[7, 'NVMe'], [d.bw, 'единая память'], [d.bw * 6, '≈ кэш']] : [[7, 'NVMe'], [d.bw, 'DDR5, 2 канала'], [d.bw * 8, '≈ кэш']];
    A.clear(svg); parts = [];
    const n = nodes.length, gap = 860 / (n - 1);
    for (let i = 0; i < n - 1; i++) {
      const [lbl, lname] = links[i];
      const thick = 4 + Math.log10(lbl) * 7;
      const x1 = 20 + i * gap + 28, x2 = 20 + (i + 1) * gap - 28;
      svg.append(A.s('line', { x1, y1: 90, x2, y2: 90, style: `stroke:var(--hw);stroke-opacity:.25;stroke-width:${thick};stroke-linecap:round` }));
      svg.append(A.s('text', { x: (x1 + x2) / 2, y: 90 - thick / 2 - 26, 'text-anchor': 'middle', style: 'font-size:11px;fill:var(--muted)', text: lname }));
      svg.append(A.s('text', { x: (x1 + x2) / 2, y: 90 - thick / 2 - 10, 'text-anchor': 'middle', style: 'font-size:12.5px;font-family:var(--font-mono);fill:var(--hw);font-weight:600', text: lbl >= 1000 ? A.fmt(lbl / 1000, 1) + ' ТБ/с' : A.fmt(lbl, 0) + ' ГБ/с' }));
      const t = W / (lbl * 1e9);
      svg.append(A.s('text', { x: (x1 + x2) / 2, y: 90 + thick / 2 + 20, 'text-anchor': 'middle', style: 'font-size:11.5px;fill:var(--muted)', text: 'веса: ' + A.dur(t) }));
      for (let k = 0; k < 4; k++) {
        const c = A.s('circle', { r: 3.5, cy: 90, cx: x1, style: 'fill:var(--hw)' });
        svg.append(c);
        parts.push({ c, x1, x2, speed: 0.12 + Math.log10(lbl) * 0.1, off: k / 4 });
      }
    }
    nodes.forEach((t, i) => {
      const x = 20 + i * gap;
      svg.append(A.s('circle', { cx: x, cy: 90, r: 22, style: 'fill:var(--surface);stroke:var(--hw);stroke-width:4' }));
      svg.append(A.s('text', { x, y: 142 + 20, 'text-anchor': 'middle', style: 'font-size:13px;font-weight:700;fill:var(--ink)', text: t }));
    });
    svg.append(A.s('text', { x: 20, y: 214, style: 'font-size:12px;fill:var(--muted)', text: s ? `Модель из стенда: ${A.gb(W)} весов · ${d.n}. Время чтения весов из ${isPC ? 'VRAM' : 'памяти'} ≈ время генерации одного токена.` : '' }));
  };
  let t = 0;
  A.loop(svg, dt => { t += dt; parts.forEach(p => { const f = (t * p.speed + p.off) % 1; p.c.setAttribute('cx', p.x1 + (p.x2 - p.x1) * f); }); }, { decorative: true });
  A.hwListeners = (A.hwListeners || []).concat([build]);
  build(A.hwState);
});

/* ================= Параллелизм ================= */
Atlas.mod('parallel', () => {
  const A = Atlas;
  const svg = A.$('#par-svg'); if (!svg) return;
  const COLS = ['inf', 'train', 'mem', 'hw'];
  const TABS = {
    data: { n: 'Data', t: '<p><b>Параллелизм по данным.</b> У каждого GPU полная копия модели, но свой кусок батча. После обратного прохода градиенты складываются между всеми GPU (all-reduce), и все делают одинаковый шаг.</p><p>Просто и эффективно, но каждая копия должна поместиться в память GPU. ZeRO/FSDP снимают это ограничение, раздавая части весов и состояний оптимизатора разным GPU.</p>' },
    tensor: { n: 'Tensor', t: '<p><b>Тензорный параллелизм.</b> Каждая большая матрица режется на части по столбцам или строкам, и GPU умножают свои части одновременно (Megatron-LM, 2019). После каждого слоя части собираются.</p><p>Требует очень быстрой связи, поэтому делается внутри одного сервера по NVLink. Так облачные провайдеры запускают крупные модели на 8 GPU.</p>' },
    pipe: { n: 'Pipeline', t: '<p><b>Конвейерный параллелизм.</b> Слои делятся на группы: GPU 1 — первые слои, GPU 2 — следующие и т. д. Батч режется на микробатчи, которые идут по конвейеру друг за другом.</p><p>Передаются только активации между соседями, но в начале и конце есть простой («пузырь»), когда часть GPU ждёт.</p>' },
    expert: { n: 'Expert', t: '<p><b>Параллелизм экспертов (MoE).</b> Attention одинаков на всех GPU, а эксперты разложены: у каждого GPU свои. Роутер отправляет каждый токен на GPU с выбранными экспертами (all-to-all), результат возвращается обратно.</p><p>Так DeepSeek-V3 и другие MoE-модели распределяют сотни экспертов.</p>' }
  };
  let cur = 'data';
  const tabs = A.$('#par-tabs');
  const btns = Object.entries(TABS).map(([k, v]) => { const b = A.el('button', { class: 'chip plain', type: 'button', 'aria-pressed': String(k === cur), text: v.n, onclick: () => { cur = k; A.pressGroup(btns, b); draw(); } }); tabs.append(b); return b; });
  const gpu = (x, y, label) => { svg.append(A.s('rect', { x, y, width: 120, height: 190, rx: 12, style: 'fill:var(--surface-2);stroke:var(--rule-strong);stroke-width:1.5' })); svg.append(A.s('text', { x: x + 60, y: y + 210, 'text-anchor': 'middle', style: 'font-size:12.5px;font-weight:600;fill:var(--ink)', text: label })); };
  const layer = (x, y, w, h, c, t) => { svg.append(A.s('rect', { x, y, width: w, height: h, rx: 5, style: `fill:var(--${c});fill-opacity:.85` })); if (t) svg.append(A.s('text', { x: x + w / 2, y: y + h / 2 + 4, 'text-anchor': 'middle', style: 'font-size:11px;fill:#fff;font-weight:600', text: t })); };
  const draw = () => {
    A.clear(svg);
    for (let gI = 0; gI < 4; gI++) {
      const x = 12 + gI * 136, y = 20;
      gpu(x, y, 'GPU ' + (gI + 1));
      if (cur === 'data') { COLS.forEach((c, l) => layer(x + 10, y + 12 + l * 36, 100, 30, c, 'слои ' + (l * 8 + 1) + '–' + (l * 8 + 8))); layer(x + 10, y + 160, 100, 20, 'base', 'батч ' + (gI + 1)); }
      if (cur === 'tensor') COLS.forEach((c, l) => { layer(x + 10, y + 12 + l * 36, 100, 30, c, `¼ матриц слоя`); });
      if (cur === 'pipe') { layer(x + 10, y + 12, 100, 138, COLS[gI], 'слои ' + (gI * 8 + 1) + '–' + (gI * 8 + 8)); layer(x + 10, y + 158, 100, 22, 'base', 'микробатч →'); }
      if (cur === 'expert') { layer(x + 10, y + 12, 100, 60, 'ring', 'attention'); layer(x + 10, y + 82, 46, 60, 'hw', 'E' + (gI * 2 + 1)); layer(x + 64, y + 82, 46, 60, 'hw', 'E' + (gI * 2 + 2)); }
    }
    const note = { data: 'all-reduce градиентов между всеми GPU', tensor: 'после каждого слоя: сбор частей по NVLink', pipe: 'активации передаются соседу →', expert: 'all-to-all: токены едут к своим экспертам' }[cur];
    svg.append(A.s('path', { d: 'M72,258 H500', style: 'stroke:var(--hw);stroke-width:2.5;stroke-dasharray:6 5;fill:none' }));
    svg.append(A.s('text', { x: 280, y: 280, 'text-anchor': 'middle', style: 'font-size:12.5px;fill:var(--hw);font-weight:600', text: note }));
    A.$('#par-info').innerHTML = TABS[cur].t;
  };
  draw();
});

/* ================= Квантизация ================= */
Atlas.mod('quant', () => {
  const A = Atlas;
  const cv = A.$('#qz-canvas'); if (!cv) return;
  const r = A.rng(11), base = Array.from({ length: 4096 }, () => A.randn(r) * 0.02);
  const outIdx = [37, 700, 1500, 2222, 3100, 4000];
  const bits = A.range('qz-bits', v => String(v), () => run());
  const modeEl = A.$('#qz-mode'), outEl = A.$('#qz-out');
  modeEl.addEventListener('change', () => run()); outEl.addEventListener('change', () => run());
  let W = [], Q = [], levels = [];
  const quantize = (arr, b) => {
    const qmax = Math.pow(2, b - 1) - 1, out = new Array(arr.length);
    const grp = modeEl.value === 'group' ? 64 : arr.length;
    levels = [];
    for (let s = 0; s < arr.length; s += grp) {
      const chunk = arr.slice(s, s + grp), mx = Math.max(...chunk.map(Math.abs)) || 1, sc = mx / qmax;
      chunk.forEach((w, i) => { out[s + i] = Math.round(w / sc) * sc; });
      if (s === 64 || grp === arr.length) for (let q = -qmax; q <= qmax; q++) levels.push(q * sc);
    }
    return out;
  };
  const run = () => {
    W = base.slice();
    if (outEl.checked) outIdx.forEach((i, k) => { W[i] = (k % 2 ? -1 : 1) * (0.22 + k * 0.01); });
    Q = quantize(W, bits());
    let mse = 0, v = 0; W.forEach((w, i) => { mse += (w - Q[i]) ** 2; v += w * w; });
    mse /= W.length; v /= W.length;
    const snr = 10 * Math.log10(v / mse), zeroed = W.filter((w, i) => Q[i] === 0 && w !== 0).length;
    const bpw = bits() + (modeEl.value === 'group' ? 16 / 64 : 0);
    const stat = (k, val) => A.el('div', { class: 'stat' }, A.el('span', { text: k }), A.el('b', { text: val }));
    A.clear(A.$('#qz-stats')).append(stat('Бит на вес (со масштабами)', A.fix(bpw, 2)), stat('Отношение сигнал/шум', A.fix(snr, 1) + ' дБ'),
      stat('Ошибка (RMS / σ)', A.fmt(Math.sqrt(mse) / Math.sqrt(v) * 100, 1) + '%'), stat('Весов, ставших нулём', A.fmt(zeroed / W.length * 100, 1) + '%'),
      stat('8B-модель займёт', A.gb(8.03e9 * bpw / 8)));
    A.$('#qz-note').textContent = modeEl.value === 'tensor' && outEl.checked
      ? 'Один масштаб на весь тензор: выбросы растянули диапазон, и почти все обычные веса попали в несколько центральных уровней, многие превратились в ноль. Переключите на группы по 64.'
      : modeEl.value === 'group' ? 'У каждой группы из 64 весов свой масштаб: выброс портит только свою группу. Цена — 16 бит на масштаб, то есть +0,25 бита на вес.' : 'Без выбросов один масштаб работает прилично, но в реальных LLM выбросы есть всегда.';
    st.redraw();
  };
  const st = A.canvas(cv, () => {
    const { ctx, w, h } = st; if (!w || !W.length) return;
    const C = A.C; ctx.clearRect(0, 0, w, h);
    const R = 0.1, bins = 120;
    const P = A.plot(ctx, { w, h, xmin: -R, xmax: R, ymin: 0, ymax: 1, xticks: [-0.1, -0.05, 0, 0.05, 0.1], xfmt: v => A.fmt(v, 2), yticks: [], pad: { l: 12, r: 12, b: 22, t: 10 } });
    const hist = new Array(bins).fill(0), qh = new Map();
    W.forEach((x, i) => { const b = Math.floor((x + R) / (2 * R) * bins); if (b >= 0 && b < bins) hist[b]++; const q = Q[i]; if (Math.abs(q) <= R) qh.set(q, (qh.get(q) || 0) + 1); });
    const mx = Math.max(...hist), qmx = Math.max(...qh.values());
    levels.forEach(l => { if (Math.abs(l) <= R) A.path(ctx, [[P.X(l), P.y0], [P.X(l), P.y0 + P.h]], A.alpha(C.mem, 0.25), 1); });
    hist.forEach((c, b) => { const x = P.X(-R + b / bins * 2 * R); ctx.fillStyle = A.alpha(C.muted, 0.35); ctx.fillRect(x, P.Y(c / mx * 0.8), P.w / bins - 0.5, P.Y(0) - P.Y(c / mx * 0.8)); });
    qh.forEach((c, q) => { const x = P.X(q); ctx.fillStyle = C.mem; ctx.fillRect(x - 1.5, P.Y(c / qmx * 0.95), 3, P.Y(0) - P.Y(c / qmx * 0.95)); });
    A.text(ctx, 'серое — исходные веса · фиолетовые столбики — квантованные значения', P.x0 + 4, P.y0 + 12, { size: 11.5, color: C.muted, halo: C.surface });
    if (outEl.checked) A.text(ctx, 'выбросы ±0,22 за пределами графика →', P.x0 + P.w - 4, P.y0 + 28, { size: 11.5, color: C.dec, align: 'right', halo: C.surface });
  });
  run();
});

/* ================= LoRA ================= */
Atlas.mod('lora', () => {
  const A = Atlas;
  const svg = A.$('#lora-svg'); if (!svg) return;
  const d = A.range('lora-d', v => A.int(Math.pow(2, v)), () => draw());
  const r = A.range('lora-r', v => String(Math.pow(2, v)), () => draw());
  const draw = () => {
    const D = Math.pow(2, d()), R = Math.pow(2, r()), S = 230, t = Math.max(2, S * R / D);
    A.clear(svg);
    svg.append(A.s('rect', { x: 20, y: 30, width: S, height: S, style: 'fill:var(--sunken);stroke:var(--rule-strong)' }));
    svg.append(A.s('text', { x: 20 + S / 2, y: 30 + S / 2, 'text-anchor': 'middle', style: 'font-size:15px;font-weight:700;fill:var(--muted)', text: 'W (заморожена)' }));
    svg.append(A.s('text', { x: 20 + S / 2, y: 22, 'text-anchor': 'middle', style: 'font-size:12px;fill:var(--muted)', text: `${D} × ${D}` }));
    svg.append(A.s('text', { x: 270, y: 30 + S / 2 + 6, style: 'font-size:22px;fill:var(--ink)', text: '+' }));
    svg.append(A.s('rect', { x: 300, y: 30, width: t, height: S, style: 'fill:var(--mem)' }));
    svg.append(A.s('text', { x: 300 + t / 2, y: 22, 'text-anchor': 'middle', style: 'font-size:12px;fill:var(--mem);font-weight:600', text: `B: ${D}×${R}` }));
    svg.append(A.s('text', { x: 300 + t + 12, y: 30 + S / 2 + 6, style: 'font-size:18px;fill:var(--ink)', text: '·' }));
    const ax = 300 + t + 30;
    svg.append(A.s('rect', { x: ax, y: 30, width: Math.min(S, 540 - ax), height: t, style: 'fill:var(--mem)' }));
    svg.append(A.s('text', { x: ax, y: 30 + t + 16, style: 'font-size:12px;fill:var(--mem);font-weight:600', text: `A: ${R}×${D}` }));
    svg.append(A.s('text', { x: 20, y: 290, style: 'font-size:12px;fill:var(--muted)', text: 'W′ = W + (α/r)·B·A — у W′ та же форма, что у W: после обучения поправку можно «влить» в веса.' }));
    const full = D * D, lo = 2 * D * R;
    const stat = (k, v) => A.el('div', { class: 'stat' }, A.el('span', { text: k }), A.el('b', { text: v }));
    const l8 = 32 * R * ((4096 + 4096) + 2 * (4096 + 1024) + (4096 + 4096) + 2 * (4096 + 14336) + (14336 + 4096));
    A.clear(A.$('#lora-stats')).append(stat('Полная матрица', A.big(full)), stat('LoRA (B + A)', A.big(lo)), stat('Доля', A.fmt(lo / full * 100, 3) + '%'),
      stat(`Llama 3.1 8B, r=${R}, все 7 матриц × 32 слоя`, A.big(l8) + ' (' + A.fmt(l8 / 8.03e9 * 100, 2) + '% модели)'));
  };
  draw();
});
