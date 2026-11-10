"""Вкладка «Атласы»: каталог web/atlas/library.json, файлы атласов и поведение библиотеки/читалки."""
import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
WEB = ROOT / "web"


def test_library_catalog_points_to_existing_atlases():
    lib = json.loads((WEB / "atlas" / "library.json").read_text(encoding="utf-8"))
    ids = [a["id"] for a in lib["atlases"]]
    assert ids == ["neural", "cluster", "typesafe"]
    for a in lib["atlases"]:
        page = WEB / a["path"]
        assert page.is_file(), a["path"]
        html = page.read_text(encoding="utf-8")
        # все подключённые скрипты и стили атласа выложены рядом (относительные пути)
        for ref in re.findall(r'(?:src|href)="((?:js/)?[\w.-]+\.(?:js|css))"', html):
            assert (page.parent / ref).is_file(), f"{a['id']}: нет {ref}"
        assert a["sections"] > 0 and a["updated"] and a["size"] > 0


def test_atlas_texts_have_no_control_characters():
    # 31.10: массовая правка типографики однажды заменила цифры на \x01 — такие поломки ловим сразу
    bad = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]")
    for f in (WEB / "atlas").rglob("*"):
        if f.suffix in {".html", ".js", ".css", ".json"}:
            m = bad.search(f.read_text(encoding="utf-8"))
            assert not m, f"{f.relative_to(WEB)}: управляющий символ {m.group(0)!r}"


def test_atlas_copies_do_not_ship_sources_or_proxy():
    for d in (WEB / "atlas").iterdir():
        if d.is_dir():
            names = {p.name for p in d.rglob("*")}
            assert not names & {"proxy.py", "index.publish.html", "PLAN.md", "facts.md"}, d.name
            assert not (d / "src").exists() and not (d / "data").exists(), d.name


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_library_and_reader_render():
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const els = new Map(), store = {};
const el = id => { if (!els.has(id)) els.set(id, { innerHTML: '', classList: { add(){}, remove(){} }, addEventListener(){}, focus(){} }); return els.get(id); };
const lib = JSON.parse(fs.readFileSync('web/atlas/library.json', 'utf8'));
const ctx = vm.createContext({
  $: el, esc: s => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c])),
  UI: { applyUi(){} }, document: { documentElement: { dataset: { theme: 'amber' } } },
  localStorage: { getItem: k => store[k] ?? null, setItem: (k, v) => { store[k] = v; } },
  fetch: async () => ({ ok: true, json: async () => lib }),
});
vm.runInContext(fs.readFileSync('web/atlases.js', 'utf8') + ';globalThis.Atlases = Atlases;', ctx);
const A = ctx.Atlases;
(async () => {
  await A.open();
  const libHtml = el('atlasWrap').innerHTML;
  assert.equal((libHtml.match(/class="atlas-card"/g) || []).length, 3);
  assert.match(libHtml, /Атлас Jev/);
  A.read('cluster');
  assert.equal(store['bf.atlas'], 'cluster');
  assert.match(el('atlasWrap').innerHTML, /src="\/atlas\/cluster\/index.html"/);
  // при следующем открытии вкладки — сразу читалка последнего атласа
  A.lib = null; el('atlasWrap').innerHTML = '';
  await A.open();
  assert.match(el('atlasWrap').innerHTML, /atlasFrame/);
  // неизвестный атлас — назад в библиотеку
  A.read('nope');
  assert.match(el('atlasWrap').innerHTML, /Библиотека атласов/);
  // нет каталога — понятное сообщение, а не пустой экран
  ctx.fetch = async () => ({ ok: false, status: 404 });
  await A.reload();
  assert.match(el('atlasWrap').innerHTML, /не выложены/);
})().catch(e => { console.error(e); process.exitCode = 1; });
"""
    r = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert r.returncode == 0, r.stderr
