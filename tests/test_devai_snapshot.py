"""B30: снапшот вводных A -> B для песочницы Dev AI (docs/ADR_DEVAI.md §3).

В архиве нет секретов (пароли, ключи HMAC, закрытые ключи), ролей узлов и
чатов пользователей; архив проверяем по хэшам; собирать может только супер-админ.
"""
import io
import json
import subprocess
import tarfile
import uuid

import pytest

import devai_snapshot as ds

CLUSTER_SECRET = "s3cr3t-cluster-hmac-0123456789"
# Литерал разбит: иначе этот файл из git archive HEAD сам блокирует снапшот кода (audit_bytes).
PEM = "-----BEGIN " + "PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END " + "PRIVATE KEY-----"


def fake_state():
    node = {"key": "pc", "name": "ПК", "tag": "ARCH", "role": "Архитектор", "system_prompt": "ТАЙНЫЙ-ПРОМПТ-РОЛИ",
            "hardware": "RTX 3060", "location": "дом", "endpoint": "http://100.64.0.7:1234/v1", "agent_url": "http://100.64.0.7:8766",
            "model": "qwen3-8b", "enabled": True, "status": "online", "vision": False, "kind": "lmstudio",
            "last_error": "connect 100.64.0.7 refused", "telemetry": {"type": "agent", "url": "http://100.64.0.7:8766", "agent_token": CLUSTER_SECRET},
            "launch": {"cmd": "lms server start"}}
    tel = {"ts": "2026-10-02T10:00:00", "host": {"hostname": "DESKTOP-X", "cpu": {"name": "Ryzen", "percent": 5}},
           "nodes": {"pc": {"online": True, "hostname": "DESKTOP-X", "platform": "Windows 11", "net": {"ip": "100.64.0.7"},
                            "cpu": {"name": "Ryzen", "percent": 12, "cores": 16}, "ram": {"total_gb": 32, "used_gb": 10, "percent": 31},
                            "gpus": [{"index": 0, "name": "RTX 3060", "mem_total_mb": 12288, "mem_used_mb": 4000, "util_percent": 40,
                                      "temp_c": 60, "power_w": 120, "serial": "GPU-SERIAL"}], "error": "", "updated_at": "x"},
                     "ghost": {"online": True}}}
    fit = {"pc": {"class": 2, "profile": "Основной", "vram_gb": 12, "ram_gb": 32, "unified": False, "gpu": "RTX 3060",
                  "bandwidth_gbs": 360, "best_model": "qwen3-8b", "kind": "lmstudio", "notes": ["x"], "stage": "y",
                  "roles": [{"id": "coder", "prompt": "ПРОМПТ-БИБЛИОТЕКИ-РОЛЕЙ"}],
                  "fits": [{"id": "qwen3-8b", "params_b": 8, "quant": "Q4_K_M", "weights_gb": 4.6, "kv_gb": 1.5, "total_gb": 6.7,
                            "budget_gb": 12, "fit": "ok", "est_tok_s": 50.1, "quality": 7.2}]}}
    settings = {"llm": {"max_tokens": 2048, "temperature": 0.3}, "council": {"rounds": 1, "moderator": "pc"},
                "files": {"max_mb": 25}, "pipeline": [{"node": "pc", "prompt": "ПРОМПТ-ШАГА"}],
                "telemetry": {"agent_token": CLUSTER_SECRET}, "security": {"allow_cidrs": ["100.64.0.0/10"]},
                "sky": {"agents": []}, "synapse": {"key_file": "x"}, "admin": {"extra_ips": ["1.2.3.4"]}}
    return {"nodes": {"pc": node}, "telemetry": tel, "fit": fit, "settings": settings}


def read_tar(path):
    with tarfile.open(path) as tar:
        return {m.name: tar.extractfile(m).read() for m in tar.getmembers() if m.isfile()}


def test_snapshot_whitelist_and_manifest(tmp_path):
    res = ds.build(fake_state(), tmp_path, who="Админ", template="t1", secrets=[CLUSTER_SECRET], now=1790000000)
    path = tmp_path / res["file"]
    blobs = read_tar(path)
    assert set(blobs) == {"MANIFEST.json", "state/nodes.json", "state/telemetry.json", "state/fit.json", "state/modes.json"}
    allb = b"".join(blobs.values()).decode("utf-8")
    for bad in (CLUSTER_SECRET, "ТАЙНЫЙ-ПРОМПТ-РОЛИ", "ПРОМПТ-БИБЛИОТЕКИ-РОЛЕЙ", "ПРОМПТ-ШАГА", "Архитектор", "100.64.0.7",
                "DESKTOP-X", "GPU-SERIAL", "lms server", "allow_cidrs", "moderator", "1.2.3.4", "ghost"):
        assert bad not in allb, bad
    nodes = json.loads(blobs["state/nodes.json"])["nodes"]
    assert nodes == {"pc": {"name": "ПК", "hardware": "RTX 3060", "kind": "lmstudio", "model": "qwen3-8b",
                            "enabled": True, "status": "online", "vision": False}}
    tel = json.loads(blobs["state/telemetry.json"])["telemetry"]
    assert tel["nodes"]["pc"]["gpus"][0]["mem_total_mb"] == 12288 and tel["nodes"]["pc"]["ram"]["total_gb"] == 32
    fit = json.loads(blobs["state/fit.json"])["fit"]["pc"]
    assert fit["best_model"] == "qwen3-8b" and fit["fits"][0]["fit"] == "ok" and "roles" not in fit
    modes = json.loads(blobs["state/modes.json"])["modes"]
    assert modes == {"llm": {"max_tokens": 2048, "temperature": 0.3}, "council": {"rounds": 1},
                     "files": {"max_mb": 25}, "pipeline": {"steps": 1}}
    man = ds.verify(path)
    assert man["who"] == "Админ" and man["template"] == "t1" and man["created_at"] == "2026-09-21T14:13:20Z"
    assert (tmp_path / (res["file"] + ".sha256")).read_text().split()[0] == res["sha256"]
    # тот же срез в то же время -> тот же архив (воспроизводимость)
    other = tmp_path / "again"
    assert ds.build(fake_state(), other, who="Админ", template="t1", secrets=[CLUSTER_SECRET], now=1790000000)["sha256"] == res["sha256"]


def test_tampered_snapshot_rejected(tmp_path):
    res = ds.build(fake_state(), tmp_path, now=1790000000)
    path = tmp_path / res["file"]
    blobs = read_tar(path)
    blobs["state/nodes.json"] = b'{"nodes": {}}\n'
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        for n, b in blobs.items():
            ti = tarfile.TarInfo(n)
            ti.size = len(b)
            tar.addfile(ti, io.BytesIO(b))
    path.write_bytes(buf.getvalue())
    with pytest.raises(ValueError):
        ds.verify(path)                                  # хэш архива
    (tmp_path / (res["file"] + ".sha256")).unlink()
    with pytest.raises(ValueError, match="nodes.json"):
        ds.verify(path)                                  # хэш файла по манифесту


@pytest.mark.parametrize("field,value", [("name", "узел " + CLUSTER_SECRET), ("hardware", PEM), ("model", "x" + CLUSTER_SECRET)])
def test_leak_blocks_snapshot(tmp_path, field, value):
    st = fake_state()
    st["nodes"]["pc"][field] = value
    with pytest.raises(ds.SnapshotLeak):
        ds.build(st, tmp_path, secrets=[CLUSTER_SECRET])
    assert not list(tmp_path.iterdir())                 # архив не создан


def test_audit_rejects_forbidden_field_names():
    for key in ("password", "agent_token", "system_prompt", "role", "threads", "endpoint", "hostname", "private_key"):
        with pytest.raises(ds.SnapshotLeak):
            ds.audit_payload({"modes": {"llm": {key: 1}}})
    ds.audit_payload({"nodes": {"admin_host": {"name": "ok"}}})    # ключи-идентификаторы узлов не проверяются как имена полей


def _git_repo(root, files):
    root.mkdir()
    for name, text in files.items():
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        (root / name).write_text(text, encoding="utf-8")
    git = lambda *a: subprocess.run(["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@t",
                                     "-c", "commit.gpgsign=false", *a], check=True, capture_output=True)
    git("init", "-q")
    git("add", "-A", "-f")                              # -f: как уже отслеживаемые файлы мимо .gitignore
    git("commit", "-q", "-m", "x")


@pytest.mark.parametrize("bad", ["data/threads.json", "data/roles.json", "data/notes.txt", "backup/threads.json",
                                 "conf/roles.json", "shield/node.key", "certs/ca.pem", "synapse.key"])
def test_tracked_work_data_blocks_code_snapshot(tmp_path, bad):
    repo = tmp_path / "repo"
    _git_repo(repo, {"hub_server.py": "x = 1\n", ".gitignore": "data/\n", bad: "МАРКЕР-РАБОЧИХ-ДАННЫХ\n"})
    out = tmp_path / "out"
    with pytest.raises(ds.SnapshotLeak, match="рабочие данные"):
        ds.build(fake_state(), out, repo_dir=repo, secrets=[CLUSTER_SECRET])
    assert not out.exists() or not list(out.iterdir())  # архив не создан


@pytest.mark.parametrize("bad, text", [
    # находка codex R-290: произвольное имя, поля чата/роли внутри JSON
    ("backup/export.json", '{"items": [{"user_chat": "МАРКЕР-ЧАТА", "node_role": "МАРКЕР-РОЛИ"}]}'),
    ("atlas/x/data/dump.json", '[{"title": "t", "messages": [{"content": "привет"}]}]'),
    ("atlas/x/data/broken.json", '{"user_chat": '),                      # нечитаемый JSON не пропускается
    ("backup/export.jsonl", '{"content": "МАРКЕР"}\n'),
    ("backup/chats.csv", "user,text\nu,МАРКЕР\n"),
    ("backup/hub.db", "SQLite format 3"),
    ("backup/export.bak", "МАРКЕР"),
    ("backup/export", "МАРКЕР"),
])
def test_work_data_by_content_or_format_blocks_code_snapshot(tmp_path, bad, text):
    repo = tmp_path / "repo"
    _git_repo(repo, {"hub_server.py": "x = 1\n", bad: text})
    out = tmp_path / "out"
    with pytest.raises(ds.SnapshotLeak, match="рабочие данные"):
        ds.build(fake_state(), out, repo_dir=repo, secrets=[CLUSTER_SECRET])
    assert not out.exists() or not list(out.iterdir())


@pytest.mark.parametrize("bad, text", [
    ("notes/export.md", "# заметки\n\n{msg}\n"),                                     # как есть, в разрешённом формате
    ("atlas/x/data/notes.json", None),                                                # JSON с \\uXXXX-экранированием
    ("tools/fixture.py", 'S = """начало\n{msg}\nконец"""\n'),                        # строка внутри кода
])
def test_live_hub_chat_text_blocks_code_snapshot(tmp_path, bad, text):
    msg = f"Личное сообщение пользователя {uuid.uuid4().hex} про отпуск"
    body = json.dumps({"text": msg}) if text is None else text.format(msg=msg)
    repo = tmp_path / "repo"
    _git_repo(repo, {"hub_server.py": "x = 1\n", bad: body})
    out = tmp_path / "out"
    with pytest.raises(ds.SnapshotLeak, match="чатов/ролей"):
        ds.build(fake_state(), out, repo_dir=repo, secrets=[CLUSTER_SECRET], private=["коротко", "x\n" + msg])
    assert not out.exists() or not list(out.iterdir())
    # без живых данных хаба тот же репозиторий проходит — значит, отказ дала именно сверка
    ds.build(fake_state(), out, repo_dir=repo, secrets=[CLUSTER_SECRET], private=["другой длинный текст чата, которого нет"])


def test_agent_sync_archive_excluded_from_code(tmp_path):
    repo = tmp_path / "repo"
    _git_repo(repo, {"hub_server.py": "x = 1\n", ".agent-sync/board.json": '{"tasks": [{"notes": "x"}], "messages": []}'})
    res = ds.build(fake_state(), tmp_path / "out", repo_dir=repo)
    with tarfile.open(fileobj=io.BytesIO(read_tar(tmp_path / "out" / res["file"])["code.tar"])) as code:
        assert not any(n.startswith(".agent-sync") for n in code.getnames())


def test_atlas_data_allowed_in_code_snapshot(tmp_path):
    repo = tmp_path / "repo"
    _git_repo(repo, {"hub_server.py": "x = 1\n",
                     "atlas/typesafe/data/examples.json": '[{"usage": {"input_tokens": 1, "output_tokens": 2}}]\n'})
    res = ds.build(fake_state(), tmp_path / "out", repo_dir=repo, secrets=[CLUSTER_SECRET])
    with tarfile.open(fileobj=io.BytesIO(read_tar(tmp_path / "out" / res["file"])["code.tar"])) as code:
        assert "atlas/typesafe/data/examples.json" in code.getnames()


# ---------------------------------------------------------------------------
# Хаб: маршрут /api/devai/snapshot
# ---------------------------------------------------------------------------

def _chat_with_message(hub, title, content):
    """Общий чат без LLM с сообщением пользователя; проверяет, что сообщение действительно сохранено."""
    st, r = hub["user"].call("/api/threads/create", {"title": title, "visibility": "shared", "llm_enabled": False})
    assert st == 200, r
    tid = r["thread"]["id"]
    st, r = hub["user"].call("/api/messages/send", {"thread_id": tid, "content": content})
    assert st == 200, r
    return tid


def test_hub_snapshot_super_admin_only_and_clean(hub):
    assert hub["user"].call("/api/devai/snapshot", {"action": "create"})[0] == 403
    assert hub["user"].call("/api/devai/snapshot", {"action": "list"})[0] == 403
    assert hub["anon"].call("/api/devai/snapshot", {"action": "create"})[0] in (401, 403)

    # чат пользователя, своя роль и промпт узла — ничего из этого не должно попасть в снапшот.
    # Маркеры уникальны на запуск: сам этот файл лежит в code.tar, литералы дали бы ложную находку.
    m = {k: f"{k}-МАРКЕР-{uuid.uuid4().hex}" for k in ("ЧАТ", "СООБЩЕНИЕ", "ПРОМПТ-РОЛИ", "ПРОМПТ-УЗЛА", "РОЛЬ-УЗЛА")}
    _chat_with_message(hub, m["ЧАТ"], m["СООБЩЕНИЕ"])
    assert hub["admin"].call("/api/role/save", {"name": "Роль B30", "prompt": m["ПРОМПТ-РОЛИ"]})[0] == 200
    st, r = hub["admin"].call("/api/state")
    key = next(iter(r["nodes"]))
    assert hub["admin"].call("/api/node/update", {"node_key": key, "system_prompt": m["ПРОМПТ-УЗЛА"], "role": m["РОЛЬ-УЗЛА"]})[0] == 200
    assert hub["admin"].call("/api/state")[1]["nodes"][key]["system_prompt"] == m["ПРОМПТ-УЗЛА"]

    st, r = hub["admin"].call("/api/devai/snapshot", {"action": "create", "template": "weekly_digest"})
    assert st == 200, r
    snap = r["snapshot"]
    path = hub["data"] / "devai" / "snapshots" / snap["file"]
    man = ds.verify(path)
    assert man["commit"] and "code.tar" in man["files"] and man["template"] == "weekly_digest@v1" and "template.json" in man["files"]
    raw = path.read_bytes()
    for marker in m.values():
        assert marker.encode("utf-8") not in raw, marker
    # ни одного секрета хаба: секрет кластера, хэши паролей, токены сессий
    sec = json.loads((hub["data"] / "secrets.json").read_text(encoding="utf-8-sig"))
    values = [sec.get("agent_secret") or ""] + list(sec.get("sessions") or {})
    values += [p.get("hash", "") for p in (sec.get("passwords") or {}).values()]
    for v in filter(None, values):
        assert v.encode() not in raw
    assert hub["admin"].token.encode() not in raw
    # тарболл кода — без data/
    with tarfile.open(fileobj=io.BytesIO(read_tar(path)["code.tar"])) as code:
        names = code.getnames()
    assert "hub_server.py" in names and not any(n.startswith("data/") for n in names)

    st, r = hub["admin"].call("/api/devai/snapshot", {"action": "list"})
    assert st == 200 and r["snapshots"][0]["sha256"] == snap["sha256"]
    st, r = hub["admin"].call("/api/security/audit", {"limit": 50})
    assert any(e.get("event") == "devai_snapshot" for e in r["events"])
    assert any(e.get("event") == "devai_snapshot_list" for e in r["events"])   # просмотр инвентаря — тоже в журнал


def test_hub_snapshot_blocked_when_live_chat_text_in_code(hub):
    # строка из devai_snapshot.py на HEAD = «чат пользователя, попавший в код»: хаб сверяет живые чаты с code.tar
    line = "Хаб (A) собирает срез своего состояния в ОДИН архив `devai-inputs-<время>.tar`"
    tid = _chat_with_message(hub, "B30 сверка", line)
    try:
        st, r = hub["admin"].call("/api/devai/snapshot", {"action": "create"})
        assert st == 409 and "чатов/ролей" in r["error"], r
        st, r = hub["admin"].call("/api/security/audit", {"limit": 20})
        assert any(e.get("event") == "devai_snapshot_blocked" for e in r["events"])
    finally:
        hub["user"].call("/api/threads/delete", {"thread_id": tid})
