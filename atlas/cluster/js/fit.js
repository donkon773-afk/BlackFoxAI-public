
Atlas.mod('fit', () => {
  const A = Atlas, D = window.BFX;
  const tbl = A.$('#fit-tbl'), detail = A.$('#fit-detail');
  if (!tbl || !D) return;
  const CTX = [2048, 4096, 8192, 16384, 32768, 65536, 131072];
  const qSel = A.$('#fit-q'), ramSel = A.$('#fit-ram'), macSel = A.$('#fit-mac'), clsChk = A.$('#fit-cls');
  D.QUANT.forEach(([n, b]) => qSel.append(A.el('option', { value: String(b) + '|' + n, text: `${n} · ${A.fmt(b, 2)} бит/вес` })));
  qSel.value = '4.85|Q4_K_M';
  D.BW_MAC.forEach(([k, label, bw]) => macSel.append(A.el('option', { value: k, text: label })));
  macSel.value = 'apple';
  const ctxR = A.range('fit-ctx', v => A.int(CTX[v]) + ' ток.', () => render());
  const pR = A.range('fit-p', v => A.fmt(v, 1) + ' млрд', () => render());
  let sel = { m: 'q9', n: 'pc' };

  const state = () => {
    const [bpw, qn] = qSel.value.split('|');
    const ram = parseFloat(ramSel.value);
    const macBw = (D.BW_MAC.find(r => r[0] === macSel.value) || D.BW_MAC[0])[2];
    return { bpw: parseFloat(bpw), qn, ram, macBw, byClass: clsChk.checked, ctxManual: CTX[ctxR()] };
  };
  const nodeParams = (n, S) => {
    const ram = S.ram;
    const bw = n.unified ? S.macBw : n.bw;
    const c = D.nodeClass(n.vram, ram, n.unified);
    return { vram: n.vram, ram, bw, unified: n.unified, cls: c, ctx: S.byClass ? c.ctx : S.ctxManual };
  };
  const models = () => D.MODELS.concat([{ id: 'custom', name: 'свой размер', p: pR(), custom: true }]);

  const render = () => {
    const S = state();
    ctxR.el.disabled = S.byClass;
    A.clear(tbl);
    const thead = A.el('thead'), trh = A.el('tr');
    trh.append(A.el('th', { scope: 'col', text: 'Модель' }));
    D.NODES.forEach(n => {
      const P = nodeParams(n, S);
      trh.append(A.el('th', { scope: 'col', class: n.enabled ? '' : 'off' },
        A.el('span', { class: 'fh-n', text: n.name }),
        A.el('span', { class: 'fh-s', text: `бюджет ${A.fmt(P.cls.budget, 1)} ГБ · ${P.bw} ГБ/с` }),
        A.el('span', { class: 'fh-s', text: `контекст ${A.int(P.ctx)}${S.byClass ? ' (класс ' + P.cls.cls + ')' : ''}` }),
        n.experimental ? A.el('span', { class: 'fh-x', text: 'эксперименты · выключен' }) : null));
    });
    thead.append(trh);
    const tbody = A.el('tbody');
    models().forEach(m => {
      const tr = A.el('tr', { class: m.own ? 'own' : '' });
      tr.append(A.el('th', { scope: 'row' }, A.el('span', { class: 'fm-n', text: m.name }),
        A.el('span', { class: 'fm-s', text: m.custom ? A.fmt(m.p, 1) + ' млрд · ползунок ниже' : m.own ? 'есть в кластере' : 'ориентир по размеру' })));
      D.NODES.forEach(n => {
        const P = nodeParams(n, S);
        const e = D.estimate(m.p, S.bpw, P.ctx, P.vram, P.ram, P.bw, P.unified);
        const F = D.FIT[e.fit];
        const here = n.model === m.name;
        const isSel = sel.m === m.id && sel.n === n.id;
        const b = A.el('button', { type: 'button', class: 'fcell', 'aria-pressed': String(isSel), style: `--c:var(--${F.c})`,
          'aria-label': `${m.name} на ${n.name}: ${F.t}, ${A.fix(e.total, 1)} из ${A.fix(e.budget, 1)} ГБ, ${e.tok ? '≈ ' + A.fmt(e.tok, 0) + ' ток/с' : 'не запустится'}` },
          A.el('span', { class: 'fc-v', text: F.t }),
          A.el('span', { class: 'fc-m', text: `${A.fix(e.total, 1)} / ${A.fix(e.budget, 1)} ГБ` }),
          A.el('span', { class: 'fc-t', text: e.tok ? '≈ ' + A.fmt(e.tok, e.tok < 10 ? 1 : 0) + ' ток/с' : '—' }),
          here ? A.el('span', { class: 'fc-here', title: 'эта модель стоит на узле', text: '★ на узле' }) : null);
        b.addEventListener('click', () => { sel = { m: m.id, n: n.id }; render(); });
        tr.append(A.el('td', { class: n.enabled ? '' : 'off' }, b));
      });
      tbody.append(tr);
    });
    tbl.append(thead, tbody);
    showDetail(S);
  };

  const showDetail = S => {
    const m = models().find(x => x.id === sel.m) || models()[1];
    const n = D.node(sel.n) || D.NODES[0];
    const P = nodeParams(n, S);
    const e = D.estimate(m.p, S.bpw, P.ctx, P.vram, P.ram, P.bw, P.unified);
    const F = D.FIT[e.fit];
    A.clear(detail);
    
    const scale = Math.max(e.total, e.budget) * 1.1;
    const pct = v => (v / scale * 100).toFixed(2) + '%';
    const bar = A.el('div', { class: 'fbar', role: 'img', 'aria-label': `Память: веса ${A.fix(e.weights, 2)}, KV ${A.fix(e.kv, 2)}, запас 0,6, бюджет ${A.fix(e.budget, 1)} ГБ` },
      A.el('span', { class: 'fb-seg', style: `width:${pct(e.weights)};--c:var(--mem)`, title: 'веса' }),
      A.el('span', { class: 'fb-seg', style: `width:${pct(e.kv)};--c:var(--inf)`, title: 'KV-кэш' }),
      A.el('span', { class: 'fb-seg', style: `width:${pct(0.6)};--c:var(--base)`, title: 'служебный запас' }),
      A.el('i', { class: 'fb-mark', style: `left:${pct(e.budget * 0.9)}`, 'data-t': '90 %' }),
      A.el('i', { class: 'fb-mark strong', style: `left:${pct(e.budget)}`, 'data-t': 'бюджет' }));
    const legend = A.el('div', { class: 'legend' },
      A.el('span', { style: '--c:var(--mem)' }, A.el('i'), `веса ${A.fix(e.weights, 2)} ГБ`),
      A.el('span', { style: '--c:var(--inf)' }, A.el('i'), `KV-кэш ${A.fix(e.kv, 2)} ГБ`),
      A.el('span', { style: '--c:var(--base)' }, A.el('i'), 'запас 0,6 ГБ'),
      A.el('span', null, `бюджет ${A.fix(e.budget, 1)} ГБ` + (P.unified ? ' (75 % общей памяти)' : ' (видеопамять)')));
    const ctxK = A.fmt(P.ctx / 1000, 3);
    const f = [
      `веса  = P · бит / 8 = ${A.fmt(m.p, 1)} · ${A.fmt(S.bpw, 2)} / 8 = ${A.fix(e.weights, 2)} ГБ`,
      `KV    = 0,012 · P · ctx / 1000 = 0,012 · ${A.fmt(m.p, 1)} · ${ctxK} = ${A.fix(e.kv, 2)} ГБ`,
      `всего = веса + KV + 0,6 = ${A.fix(e.total, 2)} ГБ`,
      P.unified ? `бюджет = 0,75 · ОЗУ = 0,75 · ${P.ram} = ${A.fix(e.budget, 1)} ГБ` : `бюджет = видеопамять = ${A.fix(e.budget, 1)} ГБ`,
      e.fit === 'ok' || e.fit === 'tight'
        ? `ток/с = 0,7 · ПСП / max(0,5; веса + 0,3·KV) = 0,7 · ${P.bw} / ${A.fix(e.weights + 0.3 * e.kv, 2)} ≈ ${A.fmt(e.tok, 1)}`
        : e.fit === 'offload'
          ? `f = 0,9·бюджет/всего = ${A.fmt(e.f * 100, 0)} % на GPU; ПСП_эфф = 1/(f/${P.bw} + (1−f)/45) = ${A.fmt(e.eff, 0)} ГБ/с; ток/с = 0,7 · ${A.fmt(e.eff, 0)} / ${A.fix(e.weights, 2)} ≈ ${A.fmt(e.tok, 1)}`
          : `не хватает даже с выгрузкой: ${A.fix(e.total, 1)} > бюджет + 0,8·ОЗУ = ${A.fix(e.budget + 0.8 * P.ram, 1)} ГБ`
    ];
    const why = {
      ok: 'Веса, кэш и служебный запас занимают не больше 90 % бюджета. Остаётся место на рост контекста и на драйвер.',
      tight: 'Модель помещается, но без запаса. Длинный разговор или ещё одна программа на GPU вытеснят часть модели в ОЗУ, и скорость упадёт в разы.',
      offload: P.unified
        ? 'На общей памяти «выгрузка» означает выход за 75 % ОЗУ, отведённых под модель. Системе остаётся мало памяти, и в реальности начнётся своп на диск. Здесь оценка хаба оптимистична.'
        : 'Часть слоёв не влезает в видеопамять и читается из ОЗУ. Хаб считает, что ОЗУ отдаёт около 45 ГБ/с. Эффективная скорость памяти — взвешенное гармоническое среднее двух шин, поэтому даже небольшая доля в ОЗУ сильно тормозит.',
      no: 'Не помещается даже с выгрузкой в ОЗУ. Нужна более сильная квантизация, меньшая модель или узел с большей памятью.'
    }[e.fit];
    const notes = [];
    if (sel.n === 'pc' && m.id === 'q9') notes.push(`Замер: ${A.fmt(D.MEASURED.pc_q9.lo, 1)}–${A.fmt(D.MEASURED.pc_q9.hi, 1)} ток/с (${D.MEASURED.pc_q9.src}) — токены ответа ÷ полное время запроса. Токены там считались как символы ÷ 3 и занижены примерно вдвое. Чистый замер ${D.CLEAN.date} по статистике LM Studio даёт генерацию 40–44 ток/с — как в оценке. Разбор — в разделе 06.`);
    if (sel.n === 'mac' && m.id === 'g12') notes.push(`Замер: ${A.fmt(D.MEASURED.mac_g12.lo, 1)}–${A.fmt(D.MEASURED.mac_g12.hi, 1)} ток/с (${D.MEASURED.mac_g12.src}). Близость к оценке случайна: в замере была 8-битная сборка MLX, а оценка считает Q4_K_M и 150 ГБ/с (чип в конфигурации не записан). Разбор — в разделе 06.`);
    if (m.moe) notes.push(`У MoE на каждый токен читаются только активные ≈ ${A.fmt(m.moe, 1)} млрд параметров, а хаб считает все веса. Реальная скорость будет в несколько раз выше оценки, а память нужна под все веса.`);
    if (n.id === 'x1650') notes.push('В таблице хаба строка «1650» = 128 ГБ/с: это настольная GTX 1650 с памятью GDDR5. У версий с GDDR6 шина быстрее, так что скорость экспериментального узла может быть занижена.');
    if (n.unified && S.macBw === 150) notes.push('Чип MacBook в конфигурации не записан. Хаб в этом случае берёт общее значение «apple» 150 ГБ/с. Выберите чип выше, чтобы пересчитать.');
    if (e.fit !== 'no' && m.p >= 8 && m.p <= 9 && P.ctx >= 8192) notes.push('Правило хаба для KV — грубое. Для Llama-3-8B точный KV-кэш — 128 КБ на токен (раздел 11 атласа): 1 ГБ на 8192 токена против 0,79 ГБ по правилу хаба.');

    detail.append(
      A.el('div', { class: 'fd-head' },
        A.el('p', { class: 'fd-title', text: `${m.name} на узле «${n.name}»` }),
        A.el('span', { class: 'pill ' + (F.c === 'hw' ? 'warn' : F.c), text: F.t })),
      bar, legend,
      A.el('pre', { class: 'code fd-f', text: f.join('\n') }),
      A.el('p', { class: 'fd-why', text: why }),
      notes.length ? A.el('ul', { class: 'fd-notes' }, notes.map(t => A.el('li', { text: t }))) : null,
      A.el('p', { class: 'atlas-links small' }, 'Почему так: ', D.atlasLink('hardware'), ' ', D.atlasLink('quant'), ' ', D.atlasLink('generation')));
  };

  [qSel, ramSel, macSel, clsChk].forEach(el => el.addEventListener('change', render));
  render();
});
