"""Агентные системы хаба BlackFox: каталог агентов и вызов их действий (вкладка «Агентные системы»).

Агент — модуль этого пакета: кортеж ACTIONS и функция handle(action, args, ctx) -> dict. Хаб передаёт в ctx только
очищенные данные кластера — ctx.telemetry() и ctx.nodes(), те же, что отдаёт MCP scope read (без адресов узлов,
системных промптов и текстов ошибок). Агенты ничего не исполняют: их решения — рекомендации человеку.

Записи каталога двух типов: "panel" — свой модуль и интерактивная страница web/<page>; "link" — агент, который уже
живёт в хабе на своей вкладке (Sky, Студия, функциональная сеть…): карточка ведёт туда, вызова через API у него нет.

Каталог — registry.json рядом. Он читается на каждый запрос,
а модуль нового агента импортируется при первом вызове, поэтому новый агент появляется без перезапуска хаба;
правка уже загруженного модуля вступает в силу после перезапуска. Как добавить агента — docs/AGENT_SYSTEMS.md.
Только стандартная библиотека: пакет импортирует ядро хаба.
"""
import importlib
import json
import re
from pathlib import Path

REGISTRY = Path(__file__).with_name("registry.json")
ID_RE = re.compile(r"^[a-z][a-z0-9-]{1,40}$")
MODULE_RE = re.compile(r"^[a-z][a-z0-9_]{1,40}$")          # только модуль этого пакета: без точек и путей
ACTION_RE = re.compile(r"^[a-z][a-z0-9_]{0,30}$")
PAGE_RE = re.compile(r"^agents/[a-z0-9-]{1,40}/index\.html$")  # страница — только под web/agents/
TAB_RE = re.compile(r"^[a-z]{2,20}$")                           # вкладка хаба (data-tab), куда ведёт запись-ссылка
TYPES = ("panel", "link")
PUBLIC_FIELDS = ("id", "type", "title", "subtitle", "about", "kind", "status", "author", "added", "accent", "tags",
                 "page", "actions", "open", "source")
MAX_ARGS_CHARS = 20000


class AgentError(Exception):
    """Ошибка запроса к агенту: текст уходит пользователю, status — код ответа хаба."""

    def __init__(self, message, status=400):
        super().__init__(message)
        self.status = status


def load_registry(path=REGISTRY):
    """Записи каталога после проверки формы. Ошибка в каталоге — ValueError: лучше отказ, чем импорт по чужому имени."""
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    agents = data.get("agents") if isinstance(data, dict) else None
    if not isinstance(agents, list):
        raise ValueError("registry.json: нет списка agents")
    seen, out = set(), []
    for a in agents:
        aid = a.get("id") if isinstance(a, dict) else None
        if not isinstance(aid, str) or not ID_RE.match(aid) or aid in seen:
            raise ValueError("registry.json: неверный или повторный id %r" % (aid,))
        a = dict(a, type=a.get("type", "panel"))
        if a["type"] not in TYPES:
            raise ValueError("registry.json: %s — тип записи panel или link" % aid)
        seen.add(aid)
        if a["type"] == "link":
            target = a.get("open")
            if not isinstance(target, dict) or not isinstance(target.get("tab"), str) or not TAB_RE.match(target["tab"]):
                raise ValueError("registry.json: %s — для ссылки нужна вкладка open.tab" % aid)
            if any(k in a for k in ("module", "page", "actions")):
                raise ValueError("registry.json: %s — у ссылки нет модуля, страницы и действий" % aid)
            out.append(a)
            continue
        if not isinstance(a.get("module"), str) or not MODULE_RE.match(a["module"]):
            raise ValueError("registry.json: %s — неверное имя модуля" % aid)
        if not isinstance(a.get("page"), str) or not PAGE_RE.match(a["page"]):
            raise ValueError("registry.json: %s — страница должна лежать в agents/<id>/index.html" % aid)
        actions = a.get("actions")
        if not isinstance(actions, list) or not actions or not all(isinstance(x, str) and ACTION_RE.match(x) for x in actions):
            raise ValueError("registry.json: %s — неверный список действий" % aid)
        out.append(a)
    return out


def module_for(entry):
    """Модуль агента. Он обязан объявить все действия из каталога и функцию handle."""
    mod = importlib.import_module(__name__ + "." + entry["module"])
    declared = getattr(mod, "ACTIONS", ())
    missing = [x for x in entry["actions"] if x not in declared]
    if missing or not callable(getattr(mod, "handle", None)):
        raise ImportError("%s: модуль не объявляет %s" % (entry["id"], ", ".join(missing) or "handle"))
    return mod


def catalog(path=REGISTRY):
    """Каталог для интерфейса: публичные поля и признак, загружается ли модуль агента."""
    out = []
    for entry in load_registry(path):
        item = {k: entry[k] for k in PUBLIC_FIELDS if k in entry}
        if entry["type"] == "link":             # вкладку хаб отдаёт сам: проверять нечего
            item["available"] = True
            out.append(item)
            continue
        try:
            module_for(entry)
            item["available"] = True
        except Exception as e:                  # сломанный агент не прячет остальных: карточка покажет, что он недоступен
            item["available"] = False
            item["problem"] = "%s: %s" % (type(e).__name__, str(e)[:160])
        out.append(item)
    return out


def call(agent_id, action, args, ctx, path=REGISTRY):
    """Выполнить действие агента над очищенным состоянием кластера из ctx."""
    entry = next((a for a in load_registry(path) if a["id"] == agent_id), None)
    if entry is None:
        raise AgentError("Неизвестный агент", 404)
    if entry["type"] == "link":
        raise AgentError("У этого агента нет панели: он работает на своей вкладке хаба", 400)
    if action not in entry["actions"]:
        raise AgentError("Неизвестное действие агента", 400)
    if not isinstance(args, dict):
        raise AgentError("args должен быть объектом", 400)
    if len(json.dumps(args, ensure_ascii=False)) > MAX_ARGS_CHARS:
        raise AgentError("Слишком большие аргументы", 413)
    try:
        mod = module_for(entry)
    except ImportError as e:
        raise AgentError("Агент недоступен: %s" % str(e)[:160], 503) from e
    result = mod.handle(action, args, ctx)
    if not isinstance(result, dict):
        raise AgentError("Агент вернул не объект", 500)
    return dict(result, agent=agent_id, action=action)
