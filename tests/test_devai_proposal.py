"""B32: пакет предложения B -> D -> A (docs/ADR_DEVAI.md §7).

Подпись Ed25519 ключом запуска, хэши файлов, привязка к вводным, однократность запуска,
строгий патч только под atlas/, отдельная версия атласа, перенос с резервной копией и откат.
"""
import base64
import hashlib
import io
import json
import os
import shutil
import subprocess
import tarfile

import pytest

import devai_proposal as dp
from conftest import ADMIN_PW, USER_PW, Client, _spawn, free_port, wait_port

INPUTS = hashlib.sha256(b"inputs").hexdigest()
PAGE = "atlas/cluster/src/c1.html"
BASE = "<h1>Кластер</h1>\n<p>старый текст</p>\n<p>конец</p>\n"
DIFF = f"""diff --git a/{PAGE} b/{PAGE}
index 1111111..2222222 100644
--- a/{PAGE}
+++ b/{PAGE}
@@ -1,3 +1,3 @@
 <h1>Кластер</h1>
-<p>старый текст</p>
+<p>новый текст</p>
 <p>конец</p>
diff --git a/atlas/cluster/src/c9.html b/atlas/cluster/src/c9.html
new file mode 100644
--- /dev/null
+++ b/atlas/cluster/src/c9.html
@@ -0,0 +1,2 @@
+<h2>Новый раздел</h2>
+<p>без перевода строки</p>
\\ No newline at end of file
"""


def tree(tmp_path):
    root = tmp_path / "repo"
    (root / PAGE).parent.mkdir(parents=True)
    (root / PAGE).write_bytes(BASE.encode())
    (root / "hub_server.py").write_bytes(b"# hub\n")
    return root


def run_key(tmp_path):
    res = dp.new_run(tmp_path / "runs.json", tmp_path / "keys", INPUTS, template="atlas-edit", who="D")
    return res, json.loads((tmp_path / "keys" / res["key_file"]).read_text())


def package(tmp_path, key, diff=DIFF, **kw):
    res = dp.build(tmp_path / "out", key=key, diff=diff, summary="правка раздела 1", aml="RPT|ok", report="кратко", **kw)
    return (tmp_path / "out" / res["file"]).read_bytes()


def retar(data, change):
    with tarfile.open(fileobj=io.BytesIO(data)) as tar:
        blobs = {m.name: tar.extractfile(m).read() for m in tar.getmembers()}
    change(blobs)
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        for n, b in blobs.items():
            ti = tarfile.TarInfo(n)
            ti.size = len(b)
            tar.addfile(ti, io.BytesIO(b))
    return buf.getvalue()


def test_ed25519_rfc8032_vector():
    seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    pub = dp.ed25519_public(seed)
    assert pub.hex() == "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    sig = dp.ed25519_sign(seed, b"")
    assert sig.hex() == ("e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
                         "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b")
    assert dp.ed25519_verify(pub, b"", sig)
    assert not dp.ed25519_verify(pub, b"x", sig)
    assert not dp.ed25519_verify(pub, b"", sig[:63] + bytes([sig[63] ^ 1]))


def test_roundtrip_stage_promote_rollback(tmp_path):
    root = tree(tmp_path)
    run, key = run_key(tmp_path)
    reg = json.loads((tmp_path / "runs.json").read_text())
    assert key["seed"] not in json.dumps(reg)                  # в реестре A только открытый ключ
    data = package(tmp_path, key, usage={"sky_calls": 2})
    checked = dp.verify(data, tmp_path / "runs.json")
    assert checked["manifest"]["run"] == run["run"] and checked["aml"] == "RPT|ok"
    assert checked["manifest"]["template"] == "atlas-edit" == key["template"]   # шаблон из выданного ключа
    assert [p["op"] for p in checked["patches"]] == ["modify", "create"]

    av = dp.AtlasVersions(tmp_path / "store", root)
    meta = av.stage(checked, data, who="D")
    assert meta["status"] == "imported" and meta["usage"] == {"sky_calls": 2}
    assert (root / PAGE).read_bytes() == BASE.encode()        # импорт рабочее дерево не трогает
    ver = tmp_path / "store" / run["run"] / "version"
    assert "новый текст" in (ver / PAGE).read_text(encoding="utf-8")
    assert (ver / "atlas/cluster/src/c9.html").read_bytes().endswith("перевода строки</p>".encode())

    av.promote(run["run"], who="D")
    assert "новый текст" in (root / PAGE).read_text(encoding="utf-8")
    assert (root / "atlas/cluster/src/c9.html").exists()
    av.rollback(run["run"], who="D")
    assert (root / PAGE).read_bytes() == BASE.encode()
    assert not (root / "atlas/cluster/src/c9.html").exists()
    assert av.meta(run["run"])["status"] == "rolled_back"

    dp.mark_imported(tmp_path / "runs.json", run["run"], run["run"])
    with pytest.raises(dp.ProposalError, match="уже импортировано"):
        dp.verify(data, tmp_path / "runs.json")               # повтор того же запуска


def test_drift_blocks_promote_and_rollback(tmp_path):
    root = tree(tmp_path)
    run, key = run_key(tmp_path)
    data = package(tmp_path, key)
    av = dp.AtlasVersions(tmp_path / "store", root)
    av.stage(dp.verify(data, tmp_path / "runs.json"), data)
    (root / PAGE).write_bytes((BASE + "<!-- правка D -->\n").encode())
    with pytest.raises(dp.ProposalError, match="изменился"):
        av.promote(run["run"])
    assert not (root / "atlas/cluster/src/c9.html").exists()  # ничего не записано
    (root / PAGE).write_bytes(BASE.encode())
    av.promote(run["run"])
    (root / PAGE).write_bytes(b"changed after apply\n")
    with pytest.raises(dp.ProposalError, match="изменился"):
        av.rollback(run["run"])
    assert av.meta(run["run"])["status"] == "applied"


def test_signature_hashes_and_binding(tmp_path):
    run, key = run_key(tmp_path)
    reg = tmp_path / "runs.json"
    data = package(tmp_path, key)

    other = dict(key, seed="11" * 32)                          # чужой ключ — подпись не сходится
    with pytest.raises(dp.ProposalError, match="подпись"):
        dp.verify(package(tmp_path, other), reg)

    def swap_diff(b):
        b["proposal.diff"] = b["proposal.diff"].replace("новый".encode(), "злой".encode())
    with pytest.raises(dp.ProposalError, match="хэш proposal.diff"):
        dp.verify(retar(data, swap_diff), reg)

    def edit_manifest(b):
        b["MANIFEST.json"] = b["MANIFEST.json"].replace("правка".encode(), "подмена".encode())
    with pytest.raises(dp.ProposalError, match="подпись"):
        dp.verify(retar(data, edit_manifest), reg)

    with pytest.raises(dp.ProposalError, match="лишний файл"):
        dp.verify(retar(data, lambda b: b.update({"run.sh": b"rm -rf /"})), reg)
    with pytest.raises(dp.ProposalError, match="нет MANIFEST.sig"):
        dp.verify(retar(data, lambda b: b.pop("MANIFEST.sig")), reg)

    with pytest.raises(dp.ProposalError, match="шаблон"):
        dp.verify(package(tmp_path, dict(key, template="other")), reg)

    wrong_inputs = dict(key, inputs_sha256="0" * 64)
    with pytest.raises(dp.ProposalError, match="вводным"):
        dp.verify(package(tmp_path, wrong_inputs), reg)
    with pytest.raises(dp.ProposalError, match="не зарегистрирован"):
        dp.verify(package(tmp_path, dict(key, run="r20260101000000-deadbeef")), reg)
    with pytest.raises(dp.ProposalError, match="не tar"):
        dp.verify(b"not a tar" * 100, reg)


@pytest.mark.parametrize("diff,err", [
    ("--- a/hub_server.py\n+++ b/hub_server.py\n@@ -1 +1 @@\n-# hub\n+# evil\n", "вне атласа"),
    ("--- a/atlas/../hub_server.py\n+++ b/atlas/../hub_server.py\n@@ -1 +1 @@\n-# hub\n+# evil\n", "путь"),
    ("--- a/atlas/.git/config\n+++ b/atlas/.git/config\n@@ -0,0 +1 @@\n+x\n", "путь"),
    ("--- a/atlas\\x.js\n+++ b/atlas\\x.js\n@@ -0,0 +1 @@\n+x\n", "путь"),
    ("diff --git a/atlas/l b/atlas/l\nnew file mode 120000\n--- /dev/null\n+++ b/atlas/l\n@@ -0,0 +1 @@\n+/etc\n", "недопустимо"),
    ("diff --git a/atlas/a b/atlas/b\nrename from atlas/a\nrename to atlas/b\n", "недопустимо"),
    ("diff --git a/atlas/x.png b/atlas/x.png\nGIT binary patch\nliteral 1\n", "недопустимо"),
    ("--- a/atlas/x\n+++ b/atlas/y\n@@ -1 +1 @@\n-a\n+b\n", "переименования"),
    (f"--- a/{PAGE}\n+++ b/{PAGE}\n@@ -1,3 +1,3 @@\n <h1>Кластер</h1>\n-<p>старый\n", "обрывается"),
    ("echo pwned\n", "непонятная"),
    ("", "пуст"),
])
def test_patch_rejected(diff, err):
    with pytest.raises(dp.ProposalError, match=err):
        dp.parse_diff(diff)


LINK_DIFF = "--- a/atlas/link/target.txt\n+++ b/atlas/link/target.txt\n@@ -1 +1 @@\n-old\n+new\n"


def make_link(link, target, kind):
    """junction (Windows, без прав администратора) или симлинк каталога; pytest.skip, если ОС не даёт создать."""
    if kind == "junction":
        if os.name != "nt":
            pytest.skip("junction — только Windows")
        r = subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(target)], capture_output=True)
        if r.returncode:
            pytest.skip("mklink /J недоступен")
    else:
        try:
            os.symlink(target, link, target_is_directory=True)
        except (OSError, NotImplementedError):
            pytest.skip("симлинки недоступны")


@pytest.mark.parametrize("kind", ["junction", "symlink"])
def test_link_in_path_never_followed(tmp_path, kind):
    """Каталог-ссылка внутри atlas/ не выводит запись наружу ни при импорте, ни при переносе, ни при откате."""
    root, ext = tree(tmp_path), tmp_path / "external"
    ext.mkdir()
    (ext / "target.txt").write_bytes(b"old\n")
    make_link(root / "atlas" / "link", ext, kind)
    with pytest.raises(dp.ProposalError, match="junction"):
        dp.apply_patch(root, dp.parse_diff(LINK_DIFF))

    # ссылка появилась после импорта: перенос отказывает, внешний файл цел
    root2 = tree(tmp_path / "b")
    (root2 / "atlas" / "link").mkdir()
    (root2 / "atlas" / "link" / "target.txt").write_bytes(b"old\n")
    run, key = run_key(tmp_path / "b")
    data = package(tmp_path / "b", key, diff=LINK_DIFF)
    av = dp.AtlasVersions(tmp_path / "b" / "store", root2)
    av.stage(dp.verify(data, tmp_path / "b" / "runs.json"), data)
    shutil.rmtree(root2 / "atlas" / "link")
    make_link(root2 / "atlas" / "link", ext, kind)
    with pytest.raises(dp.ProposalError, match="junction"):
        av.promote(run["run"])
    assert (ext / "target.txt").read_bytes() == b"old\n"
    assert av.meta(run["run"])["status"] == "imported"


def test_patch_must_apply_exactly(tmp_path):
    root = tree(tmp_path)
    shifted = DIFF.replace("@@ -1,3 +1,3 @@", "@@ -2,3 +2,3 @@")
    with pytest.raises(dp.ProposalError, match="не ложится"):
        dp.apply_patch(root, dp.parse_diff(shifted))
    (root / "atlas/cluster/src/c9.html").write_text("есть", encoding="utf-8")
    with pytest.raises(dp.ProposalError, match="уже существует"):
        dp.apply_patch(root, dp.parse_diff(DIFF))


# ---------------------------------------------------------------------------
# Хаб: /api/devai/proposal — отдельный хаб с копией рабочего дерева
# ---------------------------------------------------------------------------

@pytest.fixture(scope="module")
def hub_b32(tmp_path_factory):
    base = tmp_path_factory.mktemp("b32")
    data, root = base / "data", tree(base)
    data.mkdir()
    port = free_port()
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(data), "BLACKFOX_DEVAI_ROOT": str(root)}, base / "hub.log")
    try:
        assert wait_port(port), (base / "hub.log").read_text(encoding="utf-8")
        c = Client(f"http://127.0.0.1:{port}")
        assert c.call("/api/auth/setup", {"admin_password": ADMIN_PW, "user_password": USER_PW})[0] == 200

        def login(pw, role, cid):
            who = Client(c.base, cid=cid)
            st, r = who.call("/api/auth/login", {"password": pw, "role": role, "name": role})
            assert st == 200, r
            who.token = r["token"]
            who.password = pw          # повторный пароль (step-up) клиент даёт сам, как интерфейс
            return who
        yield {"data": data, "root": root, "base": base, "admin": login(ADMIN_PW, "admin", "b32-admin"),
               "user": login(USER_PW, "user", "b32-user")}
    finally:
        proc.kill()


def test_hub_import_apply_rollback(hub_b32):
    admin, user, data, root = hub_b32["admin"], hub_b32["user"], hub_b32["data"], hub_b32["root"]
    for action in ("list", "import", "register_run", "apply"):
        assert user.call("/api/devai/proposal", {"action": action})[0] == 403

    snaps = data / "devai" / "snapshots"
    snaps.mkdir(parents=True)
    tar = snaps / "devai-inputs-20261002T120000Z.tar"
    tar.write_bytes(b"inputs")
    (snaps / (tar.name + ".sha256")).write_text(f"{INPUTS}  {tar.name}\n", encoding="ascii")
    assert admin.call("/api/devai/proposal", {"action": "register_run", "snapshot": "../secrets.json"})[0] == 404
    st, r = admin.call("/api/devai/proposal", {"action": "register_run", "snapshot": tar.name, "template": "atlas-edit"})
    assert st == 200, r
    run = r["run"]
    assert "seed" not in json.dumps(r)                         # закрытый ключ не уходит в ответ
    key = json.loads((data / "devai" / "runs" / run["key_file"]).read_text())

    def upload(blob):
        return admin.call("/api/devai/proposal", {"action": "import", "package_b64": base64.b64encode(blob).decode()})

    good = package(hub_b32["base"], key)
    st, r = upload(package(hub_b32["base"], dict(key, seed="22" * 32)))
    assert st == 400 and "подпись" in r["error"]
    st, r = upload(good)
    assert st == 200, r
    pid = r["proposal"]["id"]
    assert pid == run["run"] and "+<p>новый текст</p>" in r["diff"] and r["aml"] == "RPT|ok"
    assert (root / PAGE).read_bytes() == BASE.encode()
    assert upload(good)[0] == 400                               # повторный импорт того же запуска

    st, r = admin.call("/api/devai/proposal", {"action": "show", "id": pid})
    assert st == 200 and r["proposal"]["status"] == "imported" and "c9.html" in r["diff"]
    assert admin.call("/api/devai/proposal", {"action": "show", "id": "../../secrets"})[0] == 409
    assert admin.call("/api/devai/proposal", {"action": "list"})[1]["proposals"][0]["id"] == pid

    st, r = admin.call("/api/devai/proposal", {"action": "apply", "id": pid})
    assert st == 200 and r["proposal"]["status"] == "applied", r
    assert "новый текст" in (root / PAGE).read_text(encoding="utf-8")
    assert admin.call("/api/devai/proposal", {"action": "reject", "id": pid})[0] == 409
    st, r = admin.call("/api/devai/proposal", {"action": "rollback", "id": pid})
    assert st == 200 and r["proposal"]["status"] == "rolled_back"
    assert (root / PAGE).read_bytes() == BASE.encode() and not (root / "atlas/cluster/src/c9.html").exists()

    assert admin.call("/api/devai/proposal", {"action": "import", "package_b64": "не base64!"})[0] == 400
    assert admin.call("/api/devai/proposal", {"action": "rollback", "id": pid})[0] == 409
    assert admin.call("/api/devai/proposal", {"action": "drop_all"})[0] == 400

    log = (data / "security.log").read_text(encoding="utf-8")
    for ev in ("devai_run_registered", "devai_proposal_imported", "devai_proposal_list", "devai_proposal_show",
               "devai_proposal_apply", "devai_proposal_rollback"):
        assert ev in log, ev
    rejected = [ln for ln in log.splitlines() if "devai_proposal_rejected" in ln]
    for mark in ("register_run 404", "import 400", "show 409", "reject 409", "rollback 409", "unknown 400"):
        assert any(mark in ln for ln in rejected), mark
    assert len(rejected) >= 8                                   # подпись, повтор, base64 и прочие отказы
    assert key["seed"] not in log
