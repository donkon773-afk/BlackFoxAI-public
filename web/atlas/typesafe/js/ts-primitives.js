/* Local educational controls for stations 04–08. Inputs are user-authored examples, never model results.
   Score confidence uses the formula TypeSafe publishes (docs.typesafe.ai/confidence, snapshot 31.10.2026). */
(function (root) {
  'use strict';
  if (typeof document === 'undefined' || !root.Atlas || !root.TSMath) return;
  const A = root.Atlas, M = root.TSMath, $ = A.$;
  const fmt = n => A.fmt(n, 3);
  const rangeValues = (host, count, prefix) => {
    host.replaceChildren();
    for (let i = 0; i < count; i++) {
      const label = document.createElement('label');
      label.textContent = prefix === 'p' ? `Вариант ${i + 1}` : `Уровень ${i}`;
      const input = document.createElement('input');
      input.type = 'range'; input.min = '0'; input.max = '100'; input.step = '1';
      input.value = String(Math.round(100 / count)); input.dataset.distribution = prefix;
      const output = document.createElement('output'); output.textContent = `${input.value} %`;
      label.append(input, output); host.append(label);
      input.addEventListener('input', () => { output.textContent = `${input.value} %`; renderDistribution(prefix); });
    }
  };
  const distribution = prefix => {
    const values = A.$$('input[data-distribution="' + prefix + '"]').map(x => Number(x.value));
    const total = values.reduce((a, b) => a + b, 0);
    return total > 0 ? values.map(x => x / total) : values.map(() => 1 / values.length);
  };
  const renderDistribution = prefix => {
    const p = distribution(prefix);
    A.$$('input[data-distribution="' + prefix + '"]').forEach((input, i) => {
      const output = input.parentElement.querySelector('output');
      if (output) output.textContent = `${Math.round(p[i] * 100)} %`;
    });
    if (prefix === 'p') {
      const confidence = M.choiceConfidence(p);
      $('#ts-choice-result').textContent = `Введённое распределение: ${p.map((x, i) => `${i + 1}: ${fmt(x)}`).join(' · ')}. Расчётный confidence: ${fmt(confidence)}.`;
    } else {
      const score = M.scoreMean(p);
      $('#ts-score-result').textContent = `Введённое распределение: ${p.map((x, i) => `${i}: ${fmt(x)}`).join(' · ')}. Средний уровень с учётом вероятностей: ${fmt(score)} из ${p.length - 1}. Confidence по формуле TypeSafe: ${fmt(M.scoreConfidence(p))} (формула Choice дала бы ${fmt(M.choiceConfidence(p))}).`;
    }
  };
  const choiceHost = $('#ts-choice-sliders'), scoreHost = $('#ts-score-sliders');
  const choiceN = $('#ts-choice-n'), scoreN = $('#ts-score-n');
  if (choiceHost && choiceN) { const draw = () => { rangeValues(choiceHost, Number(choiceN.value), 'p'); renderDistribution('p'); }; choiceN.addEventListener('change', draw); draw(); }
  if (scoreHost && scoreN) { const draw = () => { rangeValues(scoreHost, Number(scoreN.value), 's'); renderDistribution('s'); }; scoreN.addEventListener('change', draw); draw(); }

  const nv = $('#ts-noul-value'), nt = $('#ts-noul-threshold'), nfp = $('#ts-noul-fp'), nfn = $('#ts-noul-fn');
  const updateNoul = () => {
    const p = Number(nv.value), threshold = Number(nt.value), fp = Math.max(0, Number(nfp.value) || 0), fn = Math.max(0, Number(nfn.value) || 0);
    $('#ts-noul-value-out').textContent = fmt(p); $('#ts-noul-threshold-out').textContent = fmt(threshold);
    const d = M.noulDecision(p, threshold, fp, fn);
    $('#ts-noul-result').textContent = `По вашему порогу: ${d.positive ? 'положительное решение' : 'отрицательное решение'}. Ожидаемая цена ошибки при этой вероятности — ${fmt(d.expectedErrorCost)} (в условных единицах).`;
  };
  [nv, nt, nfp, nfn].filter(Boolean).forEach(x => x.addEventListener('input', updateNoul));
  if (nv && nt && nfp && nfn) updateNoul();

  const qKey = $('#ts-q-key'), qType = $('#ts-q-type'), qAdd = $('#ts-q-add'), qTree = $('#ts-q-tree'), qError = $('#ts-q-error');
  if (qKey && qType && qAdd && qTree && qError) {
    const fields = {};
    const renderTree = () => { qTree.textContent = JSON.stringify({ questions: fields }, null, 2); };
    qAdd.addEventListener('click', () => {
      const key = qKey.value.trim(), type = qType.value;
      if (!/^[A-Za-z][A-Za-z0-9_]{0,31}$/.test(key)) { qError.textContent = 'Используйте ключ из латинской буквы, цифр и подчёркивания (до 32 знаков).'; return; }
      if (Object.prototype.hasOwnProperty.call(fields, key)) { qError.textContent = `Ключ «${key}» уже используется.`; return; }
      const item = { type, instructions: `Учебный вопрос для ${key}` };
      if (type === 'choice') item.criteria = { option_a: 'Вариант A', option_b: 'Вариант B' };
      if (type === 'score') item.criteria = ['низко', 'средне', 'высоко'];
      if (type === 'box') item.instructions = `Что найти на \`photo\` для ${key}`; // у Box нет criteria
      fields[key] = item; qError.textContent = ''; renderTree();
    });
    renderTree();
  }

  const taxRoot = $('#ts-tax-root'), taxLeaf = $('#ts-tax-leaf'), taxPath = $('#ts-tax-path');
  if (taxRoot && taxLeaf && taxPath) {
    const taxonomy = {
      technical: { label: 'Технический вопрос', children: { bug_report: 'Сообщить об ошибке', feature_request: 'Предложить функцию' } },
      account: { label: 'Учётная запись и оплата', children: { billing: 'Оплата и счёт', access: 'Вход и доступ' } }
    };
    const updateTaxonomy = () => {
      const branch = taxonomy[taxRoot.value];
      taxLeaf.replaceChildren(...Object.entries(branch.children).map(([key, label]) => {
        const option = document.createElement('option'); option.value = key; option.textContent = label; return option;
      }));
      taxPath.textContent = `Choice «${branch.label}» → Choice «${branch.children[taxLeaf.value]}». В полном маршруте следующий вопрос зависит от ответа на первый.`;
    };
    taxRoot.addEventListener('change', updateTaxonomy); taxLeaf.addEventListener('change', updateTaxonomy); updateTaxonomy();
  }

  const cv = $('#ts-conf-value'), risk = $('#ts-conf-risk');
  if (cv && risk) {
    const cvThreshold = $('#ts-conf-threshold');
    const policy = { low: 'автоматическое обратимое действие', medium: 'запросить подтверждение пользователя', high: 'передать человеку' };
    const updateConfidence = () => {
      const c = Number(cv.value), threshold = Number(cvThreshold.value), action = policy[risk.value];
      $('#ts-conf-value-out').textContent = fmt(c);
      $('#ts-conf-threshold-out').textContent = fmt(threshold);
      const result = c >= threshold ? action : 'не выполнять автоматически; передать на проверку';
      $('#ts-conf-result').textContent = `При confidence ${fmt(c)} и вашем пороге ${fmt(threshold)}: ${result}.`;
    };
    cv.addEventListener('input', updateConfidence); cvThreshold.addEventListener('input', updateConfidence); risk.addEventListener('change', updateConfidence); updateConfidence();
  }
})(typeof window !== 'undefined' ? window : globalThis);
