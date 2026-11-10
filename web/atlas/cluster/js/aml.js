
Atlas.mod('aml-anatomy', () => {
  const A = Atlas;
  const frameBox = A.$('#aml-frame'), jsonBox = A.$('#aml-json'), segInfo = A.$('#aml-seg'), stats = A.$('#aml-stats');
  if (!frameBox) return;
  const env = (id, sender, seq, ms, kind, body, session) => ({ v: 'NAM/1', id, session: session || 'aml-nam', sender, recipient: 'agent_sync', seq, sent_ms: ms, ttl_ms: 60000, kind, body });
  const EX = {
    HANDOFF: {
      aml: '!AML:2|HANDOFF|aml-nam|antigravity→agent_sync|1|1790219619876|60000|tsk:T14|st:COMPLETE\nSUM:"отчёт уточнён по F1/F2"\nCHK:verify.py:PASS:"112 Python + 14 JS"\nNXT:"critic: codex"',
      json: env('m1', 'antigravity', 1, 1790219619876, 'handoff', { task: 'T14', status: 'COMPLETE', summary: 'отчёт уточнён по F1/F2', artifacts: [], checks: [{ name: 'verify.py', result: 'PASS', evidence: '112 Python + 14 JS' }], next: 'critic: codex' }),
      what: 'Исполнитель сдаёт задачу T14: сводка, проверка и что дальше.'
    },
    RES: {
      aml: '!AML:2|RES|aml-nam|codex→agent_sync|1|1790219619879|60000|rel:T14|*REJ:#T14|rs:CRITIC_RETURN',
      json: env('m1', 'codex', 1, 1790219619879, 'result', { related: 'T14', status: 'REJECTED', operations: ['T14'], reason: { code: 'CRITIC_RETURN', evidence: [] } }),
      what: 'Критик возвращает задачу T14 на доработку.'
    },
    QUERY: {
      aml: '!AML:2|QUERY|aml-nam|claude→agent_sync|1|1790219619884|60000|?WHY:#T18',
      json: env('m1', 'claude', 1, 1790219619884, 'query', { request: 'EXPLAIN', related: 'T18' }),
      what: 'Вопрос: почему задача T18 в таком состоянии (последние заметки).'
    },
    ERR: {
      aml: '!AML:2|ERR|aml-nam|codex→agent_sync|2|1790219619893|60000|err:BUSY|rel:T36',
      json: env('m2', 'codex', 2, 1790219619893, 'error', { code: 'BUSY', related: 'T36' }),
      what: 'Агент сообщает, что он на паузе по лимиту, и задача T36 подождёт.'
    },
    LAB: {
      aml: '!AML:2|RES|lab-1a2b3c4d|pc→macbook|2|1790219619900|60000|rel:D3|*REJ:#D3|rs:FACT',
      json: Object.assign(env('m2', 'pc', 2, 1790219619900, 'result', { related: 'D3', status: 'REJECTED', operations: ['D3'], reason: { code: 'FACT', evidence: [] } }, 'lab-1a2b3c4d'), { recipient: 'macbook' }),
      what: 'test-lab в хабе: узел отклоняет черновик D3 из-за фактической ошибки. Конверт ставит хаб, модель написала только «*REJ:#D3|rs:FACT».'
    }
  };
  const HEAD = [
    ['sig', 'Сигнатура и версия', 'По «!AML:2» приёмник узнаёт кадр и версию протокола.'],
    ['kind', 'Вид кадра', 'HANDOFF — сдача, RES — вердикт, QUERY — вопрос, ERR — отказ или пауза.'],
    ['ses', 'Сессия', 'В какой ленте идёт обмен: доска проекта или ветка test-lab («lab-» + начало id ветки).'],
    ['who', 'Отправитель → получатель', 'Приёмник сверяет отправителя с его файлом-ящиком и полномочиями по доске.'],
    ['seq', 'Номер кадра', 'У каждого отправителя номер только растёт. Кадр с уже виденным номером отклоняется (REPLAY).'],
    ['ms', 'Время отправки', 'Миллисекунды с 1 января 1970 года (Unix-время).'],
    ['ttl', 'Срок жизни, мс', 'Максимум схемы — 60 000 мс = 60 с. Просроченный кадр отклоняется (EXPIRED).']
  ];
  const payloadInfo = s => {
    if (/^tsk:/.test(s)) return ['Задача', 'К какой задаче относится сдача.'];
    if (/^st:/.test(s)) return ['Статус', 'PLANNED, IN_PROGRESS, BLOCKED или COMPLETE.'];
    if (/^rel:/.test(s)) return ['К чему относится', 'Объект, по которому вынесен вердикт или отказ. В JSON — related.'];
    if (/^\*(ACC|REJ)/.test(s)) return ['Операция-вердикт', '«*» — вердикт; ACC — принять, REJ — вернуть; «#» — ссылка на объект.'];
    if (/^rs:/.test(s)) return ['Код причины', 'Почему вернули: CRITIC_RETURN, в test-lab с 02.10 — FACT, UNSAFE, MISS или OTHER.'];
    if (/^\?/.test(s)) return ['Запрос', '«?» — вопрос. WHY — последние заметки по задаче (в JSON — EXPLAIN), STATUS — статус.'];
    if (/^err:/.test(s)) return ['Код ошибки', 'BUSY — «я на паузе по лимиту».'];
    if (/^SUM:/.test(s)) return ['Сводка', 'Что сделано, в кавычках. Кавычки внутри удваиваются.'];
    if (/^CHK:/.test(s)) return ['Проверка', 'имя:результат:"доказательство".'];
    if (/^NXT:/.test(s)) return ['Что дальше', 'Следующий шаг или кому передать.'];
    return ['Поле', ''];
  };
  let cur = 'RES', selSeg = 0;
  const render = () => {
    const ex = EX[cur];
    const [first, ...rest] = ex.aml.split('\n');
    const parts = first.split('|');
    const segs = [];
    parts.forEach((p, i) => {
      if (i < HEAD.length) segs.push({ text: p, cls: 'a-' + HEAD[i][0], name: HEAD[i][1], d: HEAD[i][2] });
      else { const [n, d] = payloadInfo(p); segs.push({ text: p, cls: 'a-pay', name: n, d }); }
    });
    rest.forEach(l => { const [n, d] = payloadInfo(l); segs.push({ text: l, cls: 'a-pay', name: n, d, line: true }); });
    A.clear(frameBox);
    segs.forEach((s, i) => {
      if (s.line) frameBox.append(A.el('br'));
      else if (i) frameBox.append(A.el('span', { class: 'a-bar', text: '|' }));
      const b = A.el('button', { type: 'button', class: 'a-seg ' + s.cls, 'aria-pressed': String(i === selSeg), text: s.text });
      b.addEventListener('click', () => { selSeg = i; render(); });
      b.addEventListener('pointerenter', () => showSeg(s));
      b.addEventListener('focus', () => showSeg(s));
      frameBox.append(b);
    });
    showSeg(segs[Math.min(selSeg, segs.length - 1)]);
    const j = JSON.stringify(ex.json);
    jsonBox.textContent = JSON.stringify(ex.json, null, 1);
    const ab = new TextEncoder().encode(ex.aml).length, jb = new TextEncoder().encode(j).length;
    A.clear(stats);
    stats.append(
      A.el('div', { class: 'stat' }, A.el('span', { text: 'AML, байт' }), A.el('b', { text: A.int(ab) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'JSON NAM, байт' }), A.el('b', { text: A.int(jb) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'короче в' }), A.el('b', { text: A.fmt(jb / ab, 1) + '×' })),
      A.el('p', { class: 'note', style: 'flex-basis:100%;margin:0', text: ex.what }));
  };
  const showSeg = s => { A.clear(segInfo); segInfo.append(A.el('b', { text: s.name + ': ' }), A.el('code', { text: s.text }), A.el('br'), s.d); };
  const tabs = A.$$('#aml-kinds .chip');
  tabs.forEach(b => b.addEventListener('click', () => { A.pressGroup(tabs, b); cur = b.dataset.k; selSeg = 0; render(); }));
  render();
});


window.AMLLAB = {
  makeParse: (OPTS, REASONS, LEGACY) => {
  const VERDICT_RE = /^\*(ACC|REJ):#(D\d+)(?:\|rs:([A-Z_]+))?(?:\s+(.*))?$/;
  const TEXT_RE = /^(SUM|NXT):"(.*)"$/;
  return (text, ownId, otherIds) => {
    const verdicts = {}, texts = {}, junk = [], notes = [], errors = [];
    (text || '').split(/\r?\n/).forEach(raw => {
      const line = raw.trim();
      if (!line) return;
      let m = line.match(VERDICT_RE);
      if (m) {
        let [, code, did, rs, tail] = m;
        rs = rs || '';
        if (code === 'REJ' && rs === 'STYLE') { notes.push(`${did}: STYLE — пометка об изложении, не отклонение`); code = 'ACC'; rs = ''; }
        else if (LEGACY[rs]) rs = LEGACY[rs];
        else if (rs && !REASONS[rs]) { notes.push(`${did}: код ${rs} сведён к OTHER`); rs = 'OTHER'; }
        if (tail) junk.push(tail);
        if (did === ownId) notes.push(`вердикт по своему черновику ${did} отброшен`);
        else if (!otherIds.includes(did)) errors.push(`нет черновика ${did}`);
        else {
          const prev = verdicts[did];
          
          if (prev && prev[0] !== code) { errors.push(`противоречивые вердикты для ${did}`); verdicts[did] = [code, rs || '']; }
          else if (prev) {
            
            if (rs && prev[1] && rs !== prev[1]) notes.push(`для ${did} ещё причина ${rs} — в кадр взята ${prev[1]}`);
            verdicts[did] = [code, prev[1] || rs || ''];
            return;
          } else verdicts[did] = [code, rs || ''];
        }
        return;
      }
      m = line.match(TEXT_RE);
      if (m) {
        let val = m[2].replace(/""/g, '"');
        if (val.length > OPTS.sum_chars) { val = val.slice(0, OPTS.sum_chars).trimEnd() + '…'; notes.push(`${m[1]} обрезан до ${OPTS.sum_chars} символов`); }
        texts[m[1]] = val;
        return;
      }
      junk.push(line);
    });
    otherIds.forEach(did => { if (!verdicts[did]) errors.push(`нет вердикта для ${did}`); });
    if (OPTS.format === 'res_sum' && !texts.SUM) errors.push('нет строки SUM');
    return { valid: !errors.length, strict: !errors.length && !junk.length, errors, notes, junk: junk.length, verdicts, sum: texts.SUM || '', next: texts.NXT || '' };
  };
  }
};

Atlas.mod('aml-lab', () => {
  const A = Atlas, D = window.BFX;
  const ta = A.$('#lab-in'), out = A.$('#lab-out'), frames = A.$('#lab-frames'), own = A.$('#lab-own');
  if (!ta) return;
  const OPTS = D.LAB, REASONS = D.LAB_REASONS;
  const parse = window.AMLLAB.makeParse(OPTS, REASONS, D.LAB_LEGACY);
  
  const build = (p, sender, recipient) => {
    const ses = 'lab-1a2b3c4d', ms = 1790219619900, ttl = OPTS.ttl_ms;
    let seq = 0;
    const out = [];
    Object.keys(p.verdicts).sort((a, b) => +a.slice(1) - +b.slice(1)).forEach(did => {
      const [code, rs] = p.verdicts[did];
      seq++;
      out.push(`!AML:2|RES|${ses}|${sender}→${recipient}|${seq}|${ms}|${ttl}|rel:${did}|*${code}:#${did}` + (rs ? `|rs:${rs}` : ''));
    });
    if (p.sum || p.next) {
      seq++;
      const lines = [`!AML:2|HANDOFF|${ses}|${sender}→${recipient}|${seq}|${ms}|${ttl}|tsk:CRIT|st:COMPLETE`];
      if (p.sum) lines.push(`SUM:"${p.sum.replace(/"/g, '""')}"`);
      if (p.next) lines.push(`NXT:"${p.next.replace(/"/g, '""')}"`);
      out.push(lines.join('\n'));
    }
    return out;
  };
  const PRESETS = {
    clean: '*ACC:#D2\n*REJ:#D3|rs:FACT\nSUM:"в D3 неверна формула объёма KV-кэша"\nNXT:"взять структуру D2 и пример из D3"',
    tail: '*ACC:#D2 — годится\n*REJ:#D3|rs:MISS\nSUM:"D3 не упоминает квантизацию"\nNXT:"дополнить D2 разделом о Q4"',
    contra: '*ACC:#D2\n*REJ:#D2|rs:LOGIC\n*ACC:#D3\nSUM:"оба черновика близки"',
    ownv: '*ACC:#D1\n*ACC:#D2\n*REJ:#D3|rs:MISS\nSUM:"в D3 нет примера"\nNXT:"основа — D2"',
    two: '*REJ:#D2|rs:FACT\n*REJ:#D2|rs:MISS\n*ACC:#D3\nSUM:"в D2 неверна формула и нет оговорки про GQA"\nNXT:"основа — D3"',
    style: '*REJ:#D2|rs:STYLE\n*REJ:#D3|rs:LOGIC\nSUM:"D2 верен, но сумбурен; в D3 ошибка в выводе"\nNXT:"основа — D2"',
    prose: 'Мне кажется, второй черновик лучше, а в третьем есть ошибка в расчёте. Я бы взял второй за основу.'
  };
  const run = () => {
    const ownId = own.value, all = ['D1', 'D2', 'D3'], others = all.filter(d => d !== ownId);
    const p = parse(ta.value, ownId, others);
    A.clear(out);
    const status = p.strict ? ['good', 'Кадр принят чисто (strict)'] : p.valid ? ['warn', 'Кадр принят, но с мусором (не strict)'] : ['bad', 'Кадр не принят'];
    out.append(A.el('p', null, A.el('span', { class: 'pill ' + status[0], text: status[1] })));
    const ul = A.el('ul', { class: 'lab-list' });
    others.forEach(d => {
      const v = p.verdicts[d];
      ul.append(A.el('li', null, A.el('b', { text: d + ': ' }),
        v ? (v[0] === 'ACC' ? 'годится как основа' : 'изъян' + (v[1] ? ' — ' + (REASONS[v[1]] || v[1]) : '')) : 'нет вердикта'));
    });
    if (p.sum) ul.append(A.el('li', null, A.el('b', { text: 'SUM: ' }), p.sum));
    if (p.next) ul.append(A.el('li', null, A.el('b', { text: 'NXT: ' }), p.next));
    out.append(ul);
    if (p.errors.length) out.append(A.el('p', { class: 'lab-err' }, A.el('b', { text: 'Ошибки: ' }), p.errors.join('; ') + '.'));
    if (p.notes.length) out.append(A.el('p', { class: 'note' }, 'Заметки: ' + p.notes.join('; ') + '.'));
    if (p.junk) out.append(A.el('p', { class: 'note' }, `Лишних фрагментов: ${p.junk}. Их отбросили, но кадр уже не «чистый».`));
    out.append(A.el('p', { class: 'note' }, p.valid
      ? `Что дальше: хаб соберёт кадры (справа) и передаст модератору ${OPTS.moderator_input === 'frames' ? 'сами кадры с легендой формата' : 'их расшифровку'}.`
      : `Что дальше: хаб повторит запрос с перечнем ошибок (повторов: ${OPTS.retries}). Если кадр так и не соберётся, замечания этого узла пойдут модератору прозой.`));
    frames.textContent = p.valid ? build(p, 'pc', 'macbook').join('\n\n') : '— кадры не собраны —';
  };
  const chips = A.$$('#lab-presets .chip');
  chips.forEach(b => b.addEventListener('click', () => { A.pressGroup(chips, b); ta.value = PRESETS[b.dataset.p]; run(); }));
  ta.value = PRESETS.clean;
  ta.addEventListener('input', () => { A.pressGroup(chips, null); run(); });
  own.addEventListener('change', run);
  run();
});

Atlas.mod('aml-charts', () => {
  const A = Atlas, D = window.BFX;
  const cv = A.$('#aml-pairs'), tb = A.$('#aml-live');
  if (!cv || !D) return;
  const ROWS = [
    { g: 'test-lab в хабе, живой прогон (2 × Qwen 9B)', l: 'токены замечаний', a: D.LAB_RUN.tokens_prose, b: D.LAB_RUN.tokens_aml, u: '' },
    { g: '', l: 'время раунда замечаний', a: D.LAB_RUN.s_prose, b: D.LAB_RUN.s_aml, u: ' с' },
    { g: 'Доска проекта: ночь 24.09, 14 кадров', l: 'байты', a: D.TRAFFIC.json_b, b: D.TRAFFIC.aml_b, u: '' },
    { g: '', l: 'токены Qwen 3.5', a: D.TRAFFIC.json_q, b: D.TRAFFIC.aml_q, u: '' },
    { g: '', l: 'токены OpenAI cl100k', a: D.TRAFFIC.json_t, b: D.TRAFFIC.aml_t, u: '' },
    { g: 'Эталонный набор кадров (6 примеров)', l: 'байты', a: D.REF_SET.json, b: D.REF_SET.aml, u: '' },
    { g: '', l: 'токены Qwen 3.5', a: D.REF_SET.json_q, b: D.REF_SET.aml_q, u: '' }
  ];
  const st = A.canvas(cv, () => {
    const { ctx, w, h } = st, C = A.C;
    ctx.clearRect(0, 0, w, h);
    const left = Math.min(230, w * 0.38), right = 16, bw = w - left - right - 70;
    let y = 10;
    ROWS.forEach(r => {
      if (r.g) { A.text(ctx, r.g, 0, y + 12, { size: 12.5, weight: 700, color: C.ink }); y += 22; }
      A.text(ctx, r.l, left - 10, y + 14, { size: 12, align: 'right', color: C.muted });
      const m = Math.max(r.a, r.b);
      const wa = bw * r.a / m, wb = bw * r.b / m;
      ctx.fillStyle = A.alpha(C.base, 0.75); ctx.fillRect(left, y, wa, 11);
      ctx.fillStyle = A.alpha(C.mem, 0.9); ctx.fillRect(left, y + 13, wb, 11);
      A.text(ctx, A.fmt(r.a, 1) + r.u, left + wa + 6, y + 10, { size: 11.5, mono: true, color: C.ink2 });
      A.text(ctx, A.fmt(r.b, 1) + r.u + '  −' + A.fmt((1 - r.b / r.a) * 100, 0) + ' %', left + wb + 6, y + 23, { size: 11.5, mono: true, weight: 600, color: C.mem });
      y += 34;
    });
  });
  
  const rows = D.FRAMES_LIVE.map(([k, m, s, p50, p95]) => A.el('tr', null,
    A.el('td', { text: k }), A.el('td', { text: m }),
    A.el('td', { class: 'num' }, A.el('span', { class: 'mini', style: `--w:${s}%;--c:var(--${s >= 80 ? 'good' : 'warn'})` }), (k === 'RES' && m === 'Gemma 12B') ? `${s} % → ${D.GEMMA_RES_FIX.strict} %*` : s + ' %'),
    A.el('td', { class: 'num', text: A.fix(p50, 2) + ' с' }), A.el('td', { class: 'num', text: A.fix(p95, 2) + ' с' })));
  tb.append(...rows);
});
