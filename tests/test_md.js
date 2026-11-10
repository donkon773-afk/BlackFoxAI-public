// md() из web/app.js не должен зависать ни на каком тексте модели.
// 24.09: блок ``` внутри списка с отступом давал строку «    <метка кода>», которую
// не забирал ни один блок — цикл while не продвигался, и вкладка вешала браузер.
// Запуск: node tests/test_md.js
"use strict";
const fs = require("fs");
const path = require("path");
const assert = require("assert");

const src = fs.readFileSync(path.join(__dirname, "..", "web", "app.js"), "utf8");
const start = src.indexOf("function md(src)");
assert(start >= 0, "md() не найдена в web/app.js");
let depth = 0, end = start;
for (let i = src.indexOf("{", start); i < src.length; i++) {
  if (src[i] === "{") depth++;
  else if (src[i] === "}" && --depth === 0) { end = i + 1; break; }
}
// сторож итераций: вместо зависания тест упадёт с номером строки
const body = src.slice(start, end).replace("while (i < lines.length) {",
  "let __g = 0; while (i < lines.length) { if (++__g > 200000) throw new Error('md завис на строке ' + i + ': ' + JSON.stringify(lines[i]));");
const esc = (s) => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
const md = new Function("esc", body + "; return md;")(esc);

// 1) живой случай: ответ qwen3.5-4b с блоком кода внутри списка
const live = "**Список ошибок**\n\n1. **`ping`**: пример:\n    ```python\n    res = subprocess.run(cmd)\n    ```\n2. **`council`**: `<= 2`.";
const html = md(live);
assert(html.includes("<pre") || html.includes("subprocess.run"), "код из списка потерялся");
console.log("  ✓ блок кода внутри списка с отступом не вешает разбор");

// 2) случайные тексты из «опасных» кусков markdown
const parts = ["```", "```py", "\n", "    ", "  ", "#", "## ", "> ", "|", "|---|", "- ", "* ", "1. ", "**", "*", "_", "`",
  "F0", "текст", " ", "\t", "***", "---", "~~", "[a](http://x)", "http://x.y"];
let seed = 42;
const rnd = (n) => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed % n; };
for (let k = 0; k < 3000; k++) {
  let t = "";
  for (let j = 0, n = 1 + rnd(40); j < n; j++) t += parts[rnd(parts.length)];
  md(t);
}
console.log("  ✓ 3000 случайных текстов разобраны без зависания");
console.log("\nMD TESTS PASSED");
