/* Карта станций и справка Э8–Э9. Только редакционные данные, никаких ответов модели или сетевых вызовов. */
(function (root) {
  'use strict';
  const A = root.Atlas;
  if (!A) return;

  const LINES = [
    { id: 'base', name: 'Основы · 01–03', color: 'var(--base)', y: 48, stations: [[1, 'System One'], [2, 'Калибровка'], [3, 'State']] },
    { id: 'primitive', name: 'Примитивы · 04–08', color: 'var(--ext)', y: 112, stations: [[4, 'Noul'], [5, 'Choice'], [6, 'Score'], ['06b', 'Box и изображения'], [7, 'Структура вопросов'], [8, 'Confidence']] },
    { id: 'pattern', name: 'Паттерны · 09–12', color: 'var(--train)', y: 176, stations: [[9, 'Fan-out'], [10, 'Маршрутизация'], [11, 'Составная оценка'], [12, 'Намерение']] },
    { id: 'practice', name: 'Практика · 13–18', color: 'var(--dec)', y: 240, stations: [[13, 'Слабые места'], [14, 'Playground'], [15, 'Практикум'], [16, 'Экономика'], [17, 'API и SDK'], [18, 'Cookbook']] },
    { id: 'apply', name: 'Применение и справка · 19–22', color: 'var(--srv)', y: 304, stations: [[19, 'Кластер BlackFox'], [20, 'Формулы'], [21, 'Источники'], [22, 'Глоссарий']] }
  ];
  const X = i => 42 + i * 151;

  function renderMetro() {
    const host = A.$('#ts-metro');
    if (!host) return;
    const svg = A.s('svg', { viewBox: '0 0 1000 348', role: 'group', 'aria-labelledby': 'ts-metro-title ts-metro-desc' },
      A.s('title', { id: 'ts-metro-title', text: 'Карта станций TypeSafe' }),
      A.s('desc', { id: 'ts-metro-desc', text: 'Пять тематических линий. Номер станции является ссылкой на её раздел.' }));
    // Линии соединяют станции одной темы; пунктирный ствол связывает тематические ветки.
    svg.append(A.s('path', { class: 'metro-link', d: 'M20 48 V304' }));
    LINES.forEach(line => {
      const last = line.stations.length - 1;
      svg.append(A.s('path', { class: 'metro-link', d: `M20 ${line.y} H${X(0)}` }));
      svg.append(A.s('path', { class: 'metro-line', d: `M${X(0)} ${line.y} H${X(last)}`, stroke: line.color }));
      svg.append(A.s('text', { class: 'metro-label', x: 42, y: line.y - 20, text: line.name }));
      line.stations.forEach(([number, name], i) => {
        const label = String(number).padStart(2, '0');
        const link = A.s('a', { href: `#s${label}`, class: 'metro-stop', 'aria-label': `Станция ${label}: ${name}`, style: `--metro-color:${line.color}` });
        link.append(A.s('title', { text: `Станция ${label} · ${name}` }));
        link.append(A.s('circle', { cx: X(i), cy: line.y, r: label.length > 2 ? 16 : 13 }));
        link.append(A.s('text', { x: X(i), y: line.y + .5, text: label }));
        svg.append(link);
      });
    });
    const start = A.s('a', { href: '#map', class: 'metro-stop', 'aria-label': 'Станция 00: карта метро', style: '--metro-color:var(--ink-2)' });
    start.append(A.s('title', { text: 'Станция 00 · Карта метро' }), A.s('circle', { cx: 20, cy: 20, r: 13 }), A.s('text', { x: 20, y: 20.5, text: '00' }));
    svg.append(start);
    host.replaceChildren(svg);
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', renderMetro, { once: true });
  else renderMetro();
})(typeof window !== 'undefined' ? window : globalThis);
