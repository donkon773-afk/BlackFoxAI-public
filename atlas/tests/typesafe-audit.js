// Статическая проверка typesafe/index.html: якоря, id, доступность, внешние ссылки.
// Запуск: node tests/typesafe-audit.js  (код выхода 1, если есть находки)
const fs = require('fs');
const path = require('path');
const root = path.join(__dirname, '..', 'typesafe');
const problems = [];

function contrast(hex1, hex2) {
  const luminance = hex => {
    const rgb = hex.match(/[0-9a-f]{2}/gi).map(pair => parseInt(pair, 16) / 255);
    const linear = rgb.map(c => c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
    return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2];
  };
  const values = [luminance(hex1), luminance(hex2)].sort((a, b) => b - a);
  return (values[0] + 0.05) / (values[1] + 0.05);
}

function readTokens(block) {
  return Object.fromEntries([...block.matchAll(/--([\w-]+):\s*(#[\da-f]{6})\s*;/gi)]
    .map(match => [match[1], match[2]]));
}

function tokenBlock(css, selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  return (css.match(new RegExp(`${escaped}\\s*\\{([^}]+)\\}`)) || [])[1] || '';
}

function checkTheme(name, tokens) {
  const pairs = [
    ['ink', 'bg'], ['ink', 'surface'], ['ink', 'surface-2'], ['ink', 'sunken'], ['ink', 'code-bg'],
    ['ink-2', 'bg'], ['ink-2', 'surface'], ['ink-2', 'surface-2'], ['ink-2', 'sunken'],
    ['muted', 'bg'], ['muted', 'surface'], ['muted', 'surface-2'], ['muted', 'sunken'],
    ['inf', 'bg'], ['inf', 'surface'], ['inf', 'surface-2'], ['inf', 'code-bg'],
    ['bad', 'surface'], ['good', 'surface'],
    // Station kicker text uses the line color on the station surface.
    ['base', 'surface'], ['ext', 'surface'], ['train', 'surface'], ['dec', 'surface'], ['srv', 'surface']
  ];
  for (const [foreground, background] of pairs) {
    if (!tokens[foreground] || !tokens[background]) {
      problems.push(`${name}: missing color token --${!tokens[foreground] ? foreground : background}`);
      continue;
    }
    const ratio = contrast(tokens[foreground], tokens[background]);
    if (ratio < 4.5) problems.push(`${name}: --${foreground} / --${background} contrast ${ratio.toFixed(2)}:1 < 4.5:1`);
  }
}

const baseCss = fs.readFileSync(path.join(root, 'style.css'), 'utf8');
const baseTokens = readTokens(tokenBlock(baseCss, ':root'));
const mediaDark = readTokens(tokenBlock(baseCss, ':root:not([data-theme="light"])'));
const explicitDark = readTokens(tokenBlock(baseCss, ':root[data-theme="dark"]'));
const lightOverride = readTokens(tokenBlock(baseCss, ':root:not([data-theme="dark"])'));
const explicitLight = readTokens(tokenBlock(baseCss, ':root[data-theme="light"]'));
checkTheme('light theme (system preference)', { ...baseTokens, ...lightOverride });
checkTheme('light theme (explicit)', { ...baseTokens, ...explicitLight });
checkTheme('dark theme (system preference)', { ...baseTokens, ...mediaDark });
checkTheme('dark theme (explicit)', { ...baseTokens, ...explicitDark });

// Keyboard audit: positive tabindex changes natural DOM focus order; the global
// focus-visible rule must supply an outline to every native/ARIA focus target.
const focusRule = baseCss.match(/:focus-visible\s*\{([^}]+)\}/);
if (!focusRule || !/outline:\s*(?!none\b)[^;]+/i.test(focusRule[1]))
  problems.push('style.css: global :focus-visible rule must draw an outline');
for (const m of baseCss.matchAll(/([^{}]+):focus-visible\s*\{([^}]+)\}/g)) {
  if (!/outline:\s*(?!none\b)[^;]+/i.test(m[2]) && !/outline-color\s*:/i.test(m[2]))
    problems.push(`style.css: focus-visible selector has no visible outline: ${m[1].trim()}`);
}
const practiceJs = fs.readFileSync(path.join(root, 'js', 'ts-practice.js'), 'utf8');
if (!/createElement\(['"]fieldset['"]\)/.test(practiceJs) || !/createElement\(['"]legend['"]\)/.test(practiceJs) ||
    !/createElement\(['"]label['"]\)/.test(practiceJs) || !/radio\.type\s*=\s*['"]radio['"]/.test(practiceJs) ||
    !/optionLabel\.append\(radio,/.test(practiceJs))
  problems.push('ts-practice.js: generated quiz radios must be grouped by legend and placed inside labels');

for (const name of ['index.html', 'index.publish.html']) {
  const html = fs.readFileSync(path.join(root, name), 'utf8');
  for (const m of html.matchAll(/\btabindex\s*=\s*["']?(-?\d+)/gi))
    if (Number(m[1]) > 0) problems.push(`${name}: positive tabindex ${m[1]} changes DOM focus order`);
  const ids = new Map();
  for (const m of html.matchAll(/\sid="([^"]+)"/g)) ids.set(m[1], (ids.get(m[1]) || 0) + 1);
  for (const [id, n] of ids) if (n > 1) problems.push(`${name}: повторный id ${id} ×${n}`);
  for (const m of html.matchAll(/href="#([^"]+)"/g)) if (!ids.has(m[1])) problems.push(`${name}: якорь #${m[1]} без цели`);
  for (const m of html.matchAll(/aria-(?:controls|labelledby|describedby)="([^"]+)"/g))
    for (const id of m[1].split(/\s+/)) if (!ids.has(id)) problems.push(`${name}: aria-ссылка на несуществующий id ${id}`);
  for (const m of html.matchAll(/<button\b[^>]*>/g)) if (!/\btype=/.test(m[0])) problems.push(`${name}: button без type: ${m[0].slice(0, 60)}`);
  for (const m of html.matchAll(/<a\b[^>]*target="_blank"[^>]*>/g)) if (!/rel="[^"]*noopener/.test(m[0])) problems.push(`${name}: target=_blank без noopener`);
  for (const m of html.matchAll(/<(input|select|textarea)\b[^>]*>/g)) {
    const tag = m[0];
    if (/type="(hidden|checkbox|radio)"/.test(tag) && /id=/.test(tag)) continue;
    const id = (tag.match(/\sid="([^"]+)"/) || [])[1];
    const before = html.slice(0, m.index);
    const inLabel = before.lastIndexOf('<label') > before.lastIndexOf('</label>');
    const labelled = inLabel || /aria-label(ledby)?=/.test(tag) || (id && new RegExp(`for="${id}"`).test(html));
    if (!labelled) problems.push(`${name}: поле без подписи: ${tag.slice(0, 70)}`);
  }
  for (const m of html.matchAll(/<svg\b[^>]*>/g)) if (!/role=|aria-hidden/.test(m[0])) problems.push(`${name}: svg без role/aria-hidden`);
  for (const m of html.matchAll(/<img\b[^>]*>/g)) if (!/\balt=/.test(m[0])) problems.push(`${name}: img без alt`);
  if (/(api[_-]?key|Bearer\s+[A-Za-z0-9]{16,}|sk-[A-Za-z0-9]{16,})/i.test(html.replace(/api[_-]?key["']?\s*[:=]?\s*["'`]?<[^>]*>/gi, '')) && /sk-[A-Za-z0-9]{16,}|Bearer\s+[A-Za-z0-9]{16,}/.test(html)) problems.push(`${name}: похоже на ключ`);
}

if (problems.length) { console.log(problems.join('\n')); console.log(`находок: ${problems.length}`); process.exit(1); }
console.log('audit_a11y: находок нет');
