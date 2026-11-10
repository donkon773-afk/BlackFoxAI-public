"""Готовые схемы Студии: настоящие данные web/term_templates.js проходят настоящую проверку схемы и правила уровней."""
import json
import re
import subprocess
import sys
import types
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import studio_core as core       # noqa: E402
import studio_runtime as rt      # noqa: E402

DUMP = """
const fs = require('fs'), vm = require('vm');
const ctx = vm.createContext({ Math });
vm.runInContext(fs.readFileSync('web/term_templates.js', 'utf8') + ';this.T = StudioTemplates', ctx);
const T = ctx.T, out = {};
const models = [{ engine: 'sky:gemini_api', model: '', name: 'Gemini (API)', label: 'gemini-4-argon', side: 'cloud', ready: true, efforts: ['low', 'high'] }, { engine: 'sky:deepseek', model: '', name: 'DeepSeek', label: 'deepseek-chat', side: 'cloud', ready: true, efforts: [] },
  { engine: 'sky:mistral', model: '', name: 'Mistral', label: 'mistral-large-latest', side: 'cloud', ready: true, efforts: [] },
  { engine: 'cli:codex', model: 'c', name: 'Codex · GPT', side: 'cli', ready: true, efforts: [], text_only: true }, { engine: 'cli:claude', model: 'o', name: 'Claude · Opus', side: 'cli', ready: true, efforts: [] },
  { engine: 'node:n', model: '', name: 'N', side: 'local', ready: true, efforts: [] }, { engine: 'sky:off', model: '', name: 'Z', side: 'cloud', ready: false, efforts: [] }];
for (const k of T.KINDS) out[k.id] = k.templates.map(t => { const rows = T.pool({ models }, t.mode).rows; return { id: t.id, title: t.title, mode: t.mode, write: t.seats.map(s => !!s.write), built: T.assemble(t, k.id, rows), rows: rows.map(m => m.engine) }; });
out.local = T.pool({ models: models.filter(m => m.side === 'local') }, 'plan');
out.authed = T.pool({ models: models.map(m => m.engine === 'cli:claude' ? { ...m, authed: true } : m) }, 'plan').rows.map(m => m.engine);
out.names = T.KINDS.flatMap(k => k.templates).flatMap(t => t.seats.map(s => s.name)).filter(n => !T.NEEDS[n]);
const big = models.slice(0, 3);
out.review = T.pick('review', big, new Map()).engine; out.code = T.pick('code', big, new Map()).engine; out.research = T.pick('research', big, new Map()).engine; out.fast = T.pick('fast', big, new Map()).engine;
out.spread = T.pick('code', big, new Map([['sky:deepseek', 2]])).engine;
console.log(JSON.stringify(out));
"""
KINDS = ("parallel", "chain", "council")


@pytest.fixture(scope="module")
def data():
    run = subprocess.run(["node", "-e", DUMP], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=60)
    assert run.returncode == 0, run.stderr
    return json.loads(run.stdout)


def test_every_kind_has_three_different_schemas(data):
    assert set(KINDS) <= set(data)
    for kind in KINDS:
        rows = data[kind]
        assert len(rows) == 3 and len({t["id"] for t in rows}) == 3 and len({t["title"] for t in rows}) == 3, kind


def test_shape_matches_the_kind(data):
    for t in data["parallel"]:
        assert t["built"]["links"] == []
    for t in data["chain"]:
        ids = [s["id"] for s in t["built"]["participants"]]
        assert t["built"]["links"] == [[a, b] for a, b in zip(ids, ids[1:])]
    for t in data["council"]:
        ids = [s["id"] for s in t["built"]["participants"]]
        assert t["built"]["links"] == [[a, ids[-1]] for a in ids[:-1]]


@pytest.mark.parametrize("kind", KINDS)
def test_schemas_pass_real_validation_and_writers_stand_alone(data, kind):
    for t in data[kind]:
        seats, links = core.clean_graph(t["built"]["participants"], t["built"]["links"], lambda engine: True)
        assert len(seats) == len(t["write"]) <= core.MAX_SEATS
        writers = {s["id"] for s, w in zip(seats, t["write"]) if w}
        nodes = [types.SimpleNamespace(pid=s["id"], parents=[a for a, b in links if b == s["id"]]) for s in seats]
        for level in rt.levels(nodes):
            ids = [s.pid for s in level]
            assert len(ids) == 1 or not writers & set(ids), (t["id"], ids)
        assert bool(writers) == (t["mode"] in ("default", "acceptEdits")), t["id"]


def test_roles_are_plain_and_short(data):
    for kind in KINDS:
        for t in data[kind]:
            for seat in t["built"]["participants"]:
                assert 20 < len(seat["role"]) <= 300 and not re.search(r"[<>`]", seat["role"]), seat["name"]


def test_every_role_says_what_it_needs(data):
    assert data["names"] == []


def test_models_are_matched_to_the_role(data):
    assert data["code"] == "sky:deepseek" and data["research"] == "sky:gemini_api" and data["fast"] == "sky:mistral" and data["review"] == "sky:mistral"
    assert data["spread"] == "sky:gemini_api", "занятая модель уступает близкой по силе"


def test_one_schema_uses_several_models(data):
    for kind in KINDS:
        for t in data[kind]:
            assert len({s["engine"] for s in t["built"]["participants"]}) >= 2, t["id"]


def test_claude_stays_out_until_login_is_confirmed(data):
    for kind in KINDS:
        for t in data[kind]:
            assert "cli:claude" not in t["rows"], t["id"]
            assert not any(s["engine"] == "cli:claude" for s in t["built"]["participants"])
    assert "cli:claude" in data["authed"]


def test_model_choice(data):
    for kind in KINDS:
        for t in data[kind]:
            assert ("cli:codex" in t["rows"]) == (t["mode"] == "chat"), t["id"]
            assert not {"sky:off", "node:n"} & set(t["rows"])
    assert data["local"]["cloud"] is False and data["local"]["rows"]
