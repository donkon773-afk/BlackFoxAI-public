"""Рабочие папки и сессии разработки (code_workspace.py / code_manager.py): безопасность путей, изоляция в worktree, слияние."""
import ctypes
import os
import re
import shutil
import stat
import subprocess
import sys
import threading
import time
import types
import uuid
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
import code_manager  # noqa: E402
import code_workspace as cw  # noqa: E402
from code_manager import CodeManager  # noqa: E402

TMP = ROOT / "tests" / "_tmpdata"


def git(cwd, *args):
    return subprocess.run(["git", *args], cwd=str(cwd), capture_output=True, text=True, encoding="utf-8", check=True).stdout.strip()


def _rm(func, path, _):
    os.chmod(path, stat.S_IWRITE)
    func(path)


@pytest.fixture
def repo():
    """Репозиторий внутри проекта (системный TEMP лежит в AppData — такие папки менеджер не принимает)."""
    TMP.mkdir(exist_ok=True)
    base = TMP / ("code-" + uuid.uuid4().hex[:8])
    proj = base / "proj"
    proj.mkdir(parents=True)
    git(proj, "init", "-q", "-b", "main")
    git(proj, "config", "user.email", "t@t")
    git(proj, "config", "user.name", "t")
    (proj / "app.py").write_bytes(b"def hello():\r\n    return 'hi'\r\n")
    (proj / "notes.md").write_text("one\ntwo\ntwo\n", encoding="utf-8")
    (proj / "sub").mkdir()
    (proj / "sub" / "mod.py").write_text("X = 1\n", encoding="utf-8")
    (proj / ".env").write_text("SECRET=1\n", encoding="utf-8")
    git(proj, "add", "-A")
    git(proj, "commit", "-q", "-m", "init")
    yield proj
    shutil.rmtree(base, onerror=_rm)


@pytest.fixture
def mgr(tmp_path):
    return CodeManager(tmp_path)


@pytest.fixture
def sess(mgr, repo):
    ws = mgr.add_workspace(str(repo))
    return mgr.create_session(ws["id"], "тест")


# ---- рабочие папки ---------------------------------------------------------------------

def test_workspace_validation(mgr, repo):
    for bad in ("", "relative/path", "C:\\", str(Path.home()), str(Path(os.environ.get("SystemRoot", "C:\\Windows"))), str(repo / "nope")):
        with pytest.raises(cw.CodeError):
            mgr.add_workspace(bad)
    with pytest.raises(cw.CodeError, match="корень репозитория"):
        mgr.add_workspace(str(repo / "sub"))
    plain = repo.parent / "plain"
    plain.mkdir()
    with pytest.raises(cw.CodeError):
        mgr.add_workspace(str(plain))                                          # не git-репозиторий
    ws = mgr.add_workspace(str(repo), "Мой проект")
    assert ws["name"] == "Мой проект"
    with pytest.raises(cw.CodeError, match="уже добавлена"):
        mgr.add_workspace(str(repo))
    assert CodeManager(mgr.root.parent).workspaces == [ws]                      # переживает перезапуск


# ---- пути -------------------------------------------------------------------------------

@pytest.mark.parametrize("bad", ["../x", "a/../../x", "/etc/passwd", "C:/Windows/x", "//server/share", ".git/config", "sub/.GIT/hooks/x", "a:b",
                                 "nul", "con.txt", "x\x00y", "trail. ", "a" * 500])
def test_clean_rel_rejects(bad):
    with pytest.raises(cw.CodeError):
        cw.clean_rel(bad)


def test_resolve_blocks_secrets_and_escape(sess):
    for name in (".env", ".env.local", "k.pem", "id_rsa", "secrets.json", "x/prod_secret.json", "credentials.txt"):
        with pytest.raises(cw.CodeError, match="секрет"):
            sess.resolve(name)
        with pytest.raises(cw.CodeError):
            sess.write(name, "x")
    assert sess.resolve("sub/mod.py").is_file()


def test_secret_directory_and_internal_alias_are_blocked(sess):
    with pytest.raises(cw.CodeError, match="секрет"):
        sess.resolve('credentials/private.txt')
    alias = sess.wt / 'innocent.txt'
    try:
        alias.symlink_to(sess.wt / '.env')
    except (OSError, NotImplementedError):
        pytest.skip('symbolic links unavailable')
    with pytest.raises(cw.CodeError, match="секрет"):
        sess.read('innocent.txt')


def test_symlink_escape_is_blocked(sess, tmp_path):
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "x.txt").write_text("secret", encoding="utf-8")
    link = sess.wt / "link"
    try:
        os.symlink(str(outside), str(link), target_is_directory=True)
    except (OSError, NotImplementedError):
        pytest.skip("символические ссылки недоступны без привилегий")
    with pytest.raises(cw.CodeError, match="за пределы"):
        sess.read("link/x.txt")
    assert "link" not in [e["name"] for e in sess.tree()["entries"]]


# ---- чтение/поиск ------------------------------------------------------------------------------

def test_tree_read_search(sess):
    names = [e["name"] for e in sess.tree()["entries"]]
    assert names == ["sub", "app.py", "notes.md"]                              # папки первыми; .git и .env скрыты
    assert [e["name"] for e in sess.tree("sub")["entries"]] == ["mod.py"]
    r = sess.read("notes.md", offset=2, limit=1)
    assert r["text"] == "two" and r["total_lines"] == 3 and r["truncated"] is True and r["offset"] == 2
    assert sess.read("app.py")["crlf"] is True
    (sess.wt / "bin.dat").write_bytes(b"\x00\x01\x02")
    with pytest.raises(cw.CodeError, match="бинарный"):
        sess.read("bin.dat")
    with pytest.raises(cw.CodeError):
        sess.read("missing.txt")
    hits = sess.search("TWO")["hits"]
    assert [(h["path"], h["line"]) for h in hits] == [("notes.md", 2), ("notes.md", 3)]
    assert sess.search(r"def\s+\w+", regex=True, glob="*.py")["hits"][0]["path"] == "app.py"
    assert not any(h["path"] == ".env" for h in sess.search("SECRET")["hits"])  # секретные файлы не ищутся
    with pytest.raises(cw.CodeError):
        sess.search("(", regex=True)


def test_find_files(sess):
    (sess.wt / "sub" / "deep").mkdir()
    (sess.wt / "sub" / "deep" / "x.py").write_text("", encoding="utf-8")
    (sess.wt / "key.pem").write_text("", encoding="utf-8")
    assert sess.find("*.py")["files"] == ["app.py", "sub/mod.py", "sub/deep/x.py"]
    assert sess.find("sub/*.py")["files"] == ["sub/mod.py", "sub/deep/x.py"]           # fnmatch: * проходит через /
    assert sess.find("*.pem")["files"] == [] and sess.find(".env")["files"] == []      # секретные файлы не находятся
    with pytest.raises(cw.CodeError):
        sess.find("")


# ---- запись ---------------------------------------------------------------------------------------

def test_edit_semantics_and_crlf(sess):
    assert sess.edit("app.py", "return 'hi'\n", "return 'hello'\n")["replaced"] == 1   # LF-фрагмент в CRLF-файле
    assert (sess.wt / "app.py").read_bytes() == b"def hello():\r\n    return 'hello'\r\n"
    with pytest.raises(cw.CodeError, match="2 раз"):
        sess.edit("notes.md", "two", "2")
    assert sess.edit("notes.md", "two", "2", replace_all=True)["replaced"] == 2
    with pytest.raises(cw.CodeError, match="не найден"):
        sess.edit("notes.md", "zzz", "y")
    with pytest.raises(cw.CodeError):
        sess.edit("notes.md", "", "y")
    sess.write("new/dir/file.txt", "привет")
    assert (sess.wt / "new" / "dir" / "file.txt").read_text(encoding="utf-8") == "привет"
    with pytest.raises(cw.CodeError, match="КБ"):
        sess.write("big.txt", "x" * (cw.MAX_FILE_WRITE + 1))
    assert sess.delete("new/dir/file.txt")["deleted"] is True
    with pytest.raises(cw.CodeError):
        sess.delete("new")


def test_session_edits_never_touch_user_checkout(sess, repo):
    before = (repo / "notes.md").read_text(encoding="utf-8")
    (repo / "dirty.txt").write_text("незакоммиченное", encoding="utf-8")         # чужие незакоммиченные изменения пользователя
    sess.edit("notes.md", "one", "ONE")
    sess.write("added.txt", "x")
    assert (repo / "notes.md").read_text(encoding="utf-8") == before and not (repo / "added.txt").exists()
    assert not (sess.wt / "dirty.txt").exists()                                  # агент видит закоммиченную базу
    assert git(repo, "status", "--porcelain") == "?? dirty.txt"


# ---- git ------------------------------------------------------------------------------------------------

def test_status_diff_commit(sess):
    assert sess.status() == []
    sess.edit("notes.md", "one", "ONE")
    sess.write("sub/new.py", "Y = 2\n")
    sess.delete("sub/mod.py")
    st = {(f["status"], f["path"]) for f in sess.status()}
    assert st == {("M", "notes.md"), ("A", "sub/new.py"), ("D", "sub/mod.py")}
    d = sess.diff("notes.md")["diff"]
    assert "-one" in d and "+ONE" in d and "sub/new.py" not in d
    assert "Y = 2" in sess.diff()["diff"]
    c = sess.commit("правка\nс переводом   строки")
    assert c["message"] == "правка с переводом строки" and len(c["commit"]) >= 7
    assert len(sess.status()) == 3 and "ONE" in sess.diff()["diff"]               # статус и дифф — всегда относительно базы сессии
    with pytest.raises(cw.CodeError, match="нет изменений"):
        sess.commit("x")


def test_hooks_are_disabled(sess, repo):
    hook = repo / ".git" / "hooks" / "pre-commit"
    marker = repo.parent / "hook-ran"
    hook.write_text("#!/bin/sh\necho ran > '%s'\nexit 1\n" % str(marker).replace("\\", "/"), encoding="utf-8")
    sess.edit("notes.md", "one", "ONE")
    sess.commit("с хуком")                                                         # хук пользователя не должен ни запуститься, ни заблокировать
    assert not marker.exists()


# ---- команды -------------------------------------------------------------------------------------------------

@pytest.mark.parametrize("bad", [None, 1, 1.5, True, b"bytes", ["x"], {"a": 1}])
def test_write_takes_only_text(sess, bad):
    (sess.wt / "keep.txt").write_text("важное\n", encoding="utf-8")
    with pytest.raises(cw.CodeError, match="строка"):
        sess.write("keep.txt", bad)
    with pytest.raises(cw.CodeError, match="строка"):
        sess.write("fresh/new.txt", bad)
    assert (sess.wt / "keep.txt").read_text(encoding="utf-8") == "важное\n"
    assert not (sess.wt / "fresh").exists()


@pytest.mark.parametrize("bad", [None, 1, True, b"bytes", ["x"]])
def test_edit_takes_only_text(sess, bad):
    (sess.wt / "keep.txt").write_text("alpha beta\nNone 1 True\n", encoding="utf-8")
    with pytest.raises(cw.CodeError, match="строки"):
        sess.edit("keep.txt", "beta", bad)
    with pytest.raises(cw.CodeError, match="строки"):
        sess.edit("keep.txt", bad, "x")
    assert (sess.wt / "keep.txt").read_text(encoding="utf-8") == "alpha beta\nNone 1 True\n"


def test_edit_to_empty_string_is_still_allowed(sess):
    (sess.wt / "keep.txt").write_text("alpha beta", encoding="utf-8")
    sess.edit("keep.txt", " beta", "")
    assert (sess.wt / "keep.txt").read_text(encoding="utf-8") == "alpha"


def test_edit_result_limit_is_exact_in_bytes(sess):
    path = sess.wt / "big.txt"
    tail = b"ab" * 1000                                         # 1000 символов "a": каждая замена на символ в 4 байта добавляет 3
    path.write_bytes(b"x" * (cw.MAX_FILE_WRITE - 3000 - len(tail)) + tail)
    assert sess.edit("big.txt", "a", "\U0001F600", replace_all=True)["replaced"] == 1000
    assert path.stat().st_size == cw.MAX_FILE_WRITE
    before = b"x" * (cw.MAX_FILE_WRITE - 3000 - len(tail) + 1) + tail
    path.write_bytes(before)
    with pytest.raises(cw.CodeError, match="результат больше"):
        sess.edit("big.txt", "a", "\U0001F600", replace_all=True)
    assert path.read_bytes() == before


def test_edit_single_replacement_counts_one_match(sess):
    limit = cw.MAX_FILE_WRITE
    path = sess.wt / "one.txt"
    path.write_bytes(b"k" * (limit - 3) + b"\n")
    assert sess.edit("one.txt", "\n", "\u20ac", replace_all=False)["replaced"] == 1 and path.stat().st_size == limit - 3 + 3
    path.write_bytes(b"k" * (limit - 2) + b"\n")
    with pytest.raises(cw.CodeError, match="результат больше"):
        sess.edit("one.txt", "\n", "\u20ac")


def test_edit_limit_sees_crlf_conversion(sess):
    path = sess.wt / "crlf.txt"
    path.write_bytes(b"k" * (cw.MAX_FILE_WRITE - 8) + b"a\r\nb\r\n")
    with pytest.raises(cw.CodeError, match="результат больше"):                     # каждый \n в new становится \r\n
        sess.edit("crlf.txt", "a", "1\n2\n")
    assert path.stat().st_size == cw.MAX_FILE_WRITE - 2


def test_edit_refuses_before_building_the_result(sess):
    import tracemalloc
    path = sess.wt / "many.txt"
    path.write_bytes(b"a" * 200_000)
    new = "\U0001F600" * 10
    tracemalloc.start()
    try:
        with pytest.raises(cw.CodeError, match="результат больше"):
            sess.edit("many.txt", "a", new, replace_all=True)
        peak = tracemalloc.get_traced_memory()[1]
    finally:
        tracemalloc.stop()
    assert peak < 3_000_000, peak                               # результат занял бы 8 МБ строкой и столько же при кодировании
    assert path.stat().st_size == 200_000


def test_edit_limits_fragment_length(sess):
    (sess.wt / "keep.txt").write_text("alpha", encoding="utf-8")
    with pytest.raises(cw.CodeError, match="фрагмент больше"):
        sess.edit("keep.txt", "alpha", "x" * (cw.MAX_FILE_WRITE + 1))
    with pytest.raises(cw.CodeError, match="фрагмент больше"):
        sess.edit("keep.txt", "x" * (cw.MAX_FILE_WRITE + 1), "y")


def test_needs_approval():
    for ok in ("git status", "git diff --stat main", "git log --oneline -5", "git show --stat HEAD", "git branch -a"):
        assert cw.needs_approval(ok) is False, ok
    for risky in ("pytest", "python -m pytest -q", "git status; rm -rf x", "git diff && del x", "git diff | sh", "git diff --output=x", "git status $(x)",
                  "git checkout main", "git push", "git log `x`", "echo hi", "git -c core.pager=x log", ""):
        assert cw.needs_approval(risky) is True, risky


def test_run_captures_output_and_hides_secret_env(sess, monkeypatch):
    monkeypatch.setenv("MY_SECRET_TOKEN", "hunter2")
    cmd = "Write-Output ok-$env:MY_SECRET_TOKEN-end; exit 3" if os.name == "nt" else "echo ok-$MY_SECRET_TOKEN-end; exit 3"
    r = sess.run(cmd)
    assert r["exit_code"] == 3 and "ok--end" in r["output"] and "hunter2" not in r["output"] and r["timed_out"] is False
    long = sess.run("Write-Output ('x' * 30000)" if os.name == "nt" else "head -c 30000 /dev/zero | tr '\\0' x")
    assert len(long["output"]) <= cw.MAX_OUTPUT and long["output"].startswith("…")


def test_run_timeout_kills(sess):
    r = sess.run("Start-Sleep -Seconds 30" if os.name == "nt" else "sleep 30", timeout=1)
    assert r["timed_out"] is True and r["duration_ms"] < 15000


# ---- слияние и удаление --------------------------------------------------------------------------------------------

def test_merge_into_user_branch(mgr, sess, repo):
    sess.edit("notes.md", "one", "ONE")
    out = mgr.merge(sess.id, "из агента")
    assert out["merged_into"] == "main"
    assert (repo / "notes.md").read_text(encoding="utf-8").startswith("ONE")
    assert "Merge bf-agent/" in git(repo, "log", "-1", "--format=%s")
    with pytest.raises(cw.CodeError, match="нет новых коммитов"):
        mgr.merge(sess.id)


@pytest.mark.parametrize("name", ["data", "cache.db", "vendor/deep/x.txt"])
def test_merge_never_replaces_content_outside_git(mgr, sess, repo, name):
    """Игнорируемое git считает расходным: файл ветки стёр бы папку data/ молча, вернуть её нечем."""
    (repo / ".gitignore").write_text("data/\ncache.db\nvendor\n", encoding="utf-8")
    git(repo, "add", ".gitignore")
    git(repo, "commit", "-qm", "правила")
    keep = {"data": "data/users.json", "cache.db": "cache.db", "vendor/deep/x.txt": "vendor"}[name]
    (repo / keep).parent.mkdir(parents=True, exist_ok=True)
    (repo / keep).write_text("ДАННЫЕ", encoding="utf-8")
    sess.write(name, "из ветки")
    subprocess.run(["git", "add", "-Af", "."], cwd=str(sess.wt), capture_output=True)
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "файл"], cwd=str(sess.wt), capture_output=True)
    with pytest.raises(cw.CodeError, match="вне git"):
        mgr.merge(sess.id)
    assert (repo / keep).read_text(encoding="utf-8") == "ДАННЫЕ"


def test_merge_conflict_is_refused_up_front_and_wrong_branch_refused(mgr, sess, repo, git_merges):
    sess.edit("notes.md", "one", "FROM-AGENT")
    (repo / "notes.md").write_text("FROM-USER\ntwo\ntwo\n", encoding="utf-8")
    git(repo, "commit", "-qam", "user edit")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="конфликт в notes.md. Папка не изменена"):
        mgr.merge(sess.id)
    assert folder(repo) == before and not git_merges                               # git merge не вызывался, откатывать нечего
    assert (repo / "notes.md").read_text(encoding="utf-8").startswith("FROM-USER")
    git(repo, "checkout", "-q", "-b", "other")
    with pytest.raises(cw.CodeError, match="сейчас ветка other"):
        mgr.merge(sess.id)


# ---- «Влить»: результат считается заранее -------------------------------------------------------------------------

def folder(repo):
    """Всё, что видит пользователь: файлы с содержимым и временем, индекс и голова. read-tree --reset переписал бы файлы, и время выдало бы откат."""
    files = {p: (p.read_bytes(), p.stat().st_mtime_ns) for p in repo.rglob("*") if p.is_file() and ".git" not in p.parts}
    return files, git(repo, "status", "--porcelain", "--ignored"), git(repo, "rev-parse", "HEAD"), (repo / ".git" / "MERGE_HEAD").exists()


def commit(path, msg="c"):
    git(path, "add", "-A")
    git(path, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", msg)


def write(repo, rel, text="x\n"):
    path = repo / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


@pytest.fixture
def git_merges(mgr, monkeypatch):
    """Вызовы настоящего git merge: его отказ откатывает папку и может не вернуть правки."""
    calls, real = [], mgr.git.run
    monkeypatch.setattr(mgr.git, "run", lambda cwd, *a, **k: real(cwd, *a, **k) if a[0] != "merge" or calls.append(a) else None)
    return calls


def new_session(mgr, sess):
    return mgr.create_session(sess.rec["ws_id"], "вторая")


def old_tree(repo):
    """Папка, которую git опознает как переименованную, и игнорируемое рядом."""
    write(repo, ".gitignore", "data/\n/new/local.json\n/new/extra.log\n")
    for name in "abc":
        write(repo, "old/%s.py" % name, "содержимое %s\n" % (name * 40))
    commit(repo, "папка")


def test_main_moved_the_folder_with_ignored_data_under_a_branch_file(mgr, sess, repo, git_merges):
    """Находка 7: файл ветки app/data уезжает за переименованием в core/data, а merge --abort стирал игнорируемую папку."""
    old_tree(repo)
    write(repo, "old/data/users.json", "ДАННЫЕ")
    write(repo, "old/data/deep/keys.json", "КЛЮЧИ")
    s = new_session(mgr, sess)
    s.write("old/data", "файл ветки")
    git(repo, "mv", "old", "core")
    git(repo, "commit", "-qm", "перенос")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="конфликт в core/data. Папка не изменена"):
        mgr.merge(s.id)
    assert folder(repo) == before and not git_merges
    assert (repo / "core" / "data" / "deep" / "keys.json").read_text(encoding="utf-8") == "КЛЮЧИ"


def test_main_moved_the_folder_under_a_new_branch_file(mgr, sess, repo, git_merges):
    old_tree(repo)
    s = new_session(mgr, sess)
    s.write("old/local.json", "из ветки")
    git(repo, "mv", "old", "new")
    git(repo, "commit", "-qm", "перенос")
    write(repo, "new/local.json", "СЕКРЕТ")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="конфликт в new/local.json"):
        mgr.merge(s.id)
    assert folder(repo) == before and not git_merges


def test_branch_moved_the_folder_under_a_new_file_of_main(mgr, sess, repo, git_merges):
    old_tree(repo)
    s = new_session(mgr, sess)
    git(s.wt, "mv", "old", "new")
    write(repo, "old/extra.log", "из main")
    git(repo, "add", "old/extra.log")
    git(repo, "commit", "-qm", "файл")
    write(repo, "new/extra.log", "СЕКРЕТ")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="конфликт в new/extra.log"):
        mgr.merge(s.id)
    assert folder(repo) == before and not git_merges


def test_clean_result_is_checked_by_its_own_paths_not_by_the_branch_diff(mgr, sess, repo, git_merges):
    """С merge.directoryRenames слияние чистое, но файл ветки old/local.json ляжет в new/local.json: этого пути нет в merge-base..tip."""
    old_tree(repo)
    git(repo, "config", "merge.directoryRenames", "true")
    s = new_session(mgr, sess)
    s.write("old/local.json", "из ветки")
    git(repo, "mv", "old", "new")
    git(repo, "commit", "-qm", "перенос")
    write(repo, "new/local.json", "СЕКРЕТ")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="вне git: new/local.json"):
        mgr.merge(s.id)
    assert folder(repo) == before and not git_merges


@pytest.mark.parametrize("mark", ["--assume-unchanged", "--skip-worktree"])
def test_hidden_local_edit_on_a_merged_path_is_refused(mgr, sess, repo, git_merges, mark):
    """git не видит такую правку и в stash её не кладёт: отказ по другому файлу уже стирал её."""
    sess.edit("notes.md", "one", "AGENT")
    git(repo, "update-index", mark, "notes.md")
    write(repo, "notes.md", "ЛОКАЛЬНО\n")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="в тех же файлах: notes.md. Папка не изменена"):
        mgr.merge(sess.id)
    assert folder(repo) == before and not git_merges


def test_hidden_local_edit_aside_of_the_merge_stays(mgr, sess, repo):
    sess.edit("notes.md", "one", "AGENT")
    git(repo, "update-index", "--assume-unchanged", "sub/mod.py")
    write(repo, "sub/mod.py", "ЛОКАЛЬНО\n")
    mgr.merge(sess.id)
    assert (repo / "sub" / "mod.py").read_text(encoding="utf-8") == "ЛОКАЛЬНО\n"
    assert (repo / "notes.md").read_text(encoding="utf-8").startswith("AGENT")


def test_renamed_file_is_checked_on_both_sides(mgr, sess, repo, git_merges):
    write(repo, ".gitignore", "/moved.md\n")
    commit(repo, "правила")
    s = new_session(mgr, sess)
    git(s.wt, "mv", "notes.md", "moved.md")
    write(repo, "moved.md", "ДАННЫЕ")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="вне git: moved.md"):
        mgr.merge(s.id)
    assert folder(repo) == before
    os.remove(repo / "moved.md")
    write(repo, "notes.md", "ПРАВКА\n")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="в тех же файлах: notes.md"):
        mgr.merge(s.id)
    assert folder(repo) == before and not git_merges


def test_refused_merge_names_a_dirty_file_the_branch_deletes(mgr, sess, repo, git_merges):
    sess.delete("notes.md")
    write(repo, "notes.md", "ПРАВКА\n")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="в тех же файлах: notes.md"):
        mgr.merge(sess.id)
    assert folder(repo) == before and not git_merges


@pytest.mark.skipif(os.name != "nt", reason="регистронезависимая файловая система")
def test_dirty_file_differing_from_a_merged_path_by_case_is_refused(mgr, sess, repo, git_merges):
    blob = subprocess.run(["git", "hash-object", "-w", "--stdin"], cwd=str(sess.wt), input=b"X\n", capture_output=True).stdout.decode().strip()
    git(sess.wt, "update-index", "--add", "--cacheinfo", "100644,%s,NOTES.MD" % blob)
    git(sess.wt, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "регистр")
    write(repo, "notes.md", "ПРАВКА\n")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="в тех же файлах: notes.md"):
        mgr.merge(sess.id)
    assert folder(repo) == before and not git_merges


@pytest.mark.parametrize("prepare", [["add", "sub/mod.py"], ["add", "-N", "other.txt"]], ids=["staged", "intent-to-add"])
def test_anything_in_the_index_refuses_even_aside_of_the_merge(mgr, sess, repo, git_merges, prepare):
    """git требует индекс, равный HEAD: отказ был бы на любом таком файле, и шёл бы через read-tree --reset -u."""
    sess.edit("notes.md", "one", "AGENT")
    write(repo, "sub/mod.py", "ПОДГОТОВЛЕНО\n")
    write(repo, "other.txt", "НОВЫЙ\n")
    git(repo, *prepare)
    write(repo, "app.py", "РЯДОМ\n")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="подготовлены изменения: %s" % prepare[-1]):
        mgr.merge(sess.id)
    assert folder(repo) == before and not git_merges


@pytest.mark.skipif(os.name != "nt", reason="только Windows не даёт заменить открытый файл")
def test_file_held_by_another_program_is_refused_before_git(mgr, sess, repo, git_merges):
    """Находка 8: чистый файл открыт в другой программе. Отказ git откатывал папку, а правка assume-unchanged рядом в stash не попадает."""
    sess.edit("notes.md", "one", "AGENT")
    git(repo, "update-index", "--assume-unchanged", "sub/mod.py")
    write(repo, "sub/mod.py", "ЛОКАЛЬНО\n")
    write(repo, "app.py", "РЯДОМ\n")
    before = folder(repo)
    with open(repo / "notes.md", "rb"), pytest.raises(cw.CodeError, match="заняты другой программой: notes.md"):
        mgr.merge(sess.id)
    assert folder(repo) == before and not git_merges


def test_tracked_file_may_become_a_folder(mgr, sess, repo):
    (sess.wt / "notes.md").unlink()
    sess.write("notes.md/inner.txt", "внутри")
    mgr.merge(sess.id)
    assert (repo / "notes.md" / "inner.txt").read_text(encoding="utf-8") == "внутри"
    assert git(repo, "status", "--porcelain") == ""


def test_tracked_folder_may_become_a_file(mgr, sess, repo):
    shutil.rmtree(sess.wt / "sub")
    sess.write("sub", "теперь файл")
    write(repo, "sub/empty/.keep").unlink()                                        # пустая папка содержимого не хранит
    mgr.merge(sess.id)
    assert (repo / "sub").read_text(encoding="utf-8") == "теперь файл"
    assert git(repo, "status", "--porcelain") == ""


def test_empty_folder_on_a_file_path_is_not_content(mgr, sess, repo):
    sess.write("fresh", "файл")
    (repo / "fresh").mkdir()
    mgr.merge(sess.id)
    assert (repo / "fresh").read_text(encoding="utf-8") == "файл"


@pytest.mark.parametrize("ignored", ["sub/__pycache__/x.pyc", "sub/deep/er/x.log"])
def test_folder_replaced_by_a_file_keeps_ignored_content(mgr, sess, repo, git_merges, ignored):
    write(repo, ".gitignore", "__pycache__/\n*.log\n")
    commit(repo, "правила")
    s = new_session(mgr, sess)
    shutil.rmtree(s.wt / "sub")
    s.write("sub", "теперь файл")
    write(repo, ignored, "ДАННЫЕ")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="вне git: " + re.escape(ignored)):
        mgr.merge(s.id)
    assert folder(repo) == before and not git_merges


def test_similar_name_of_a_tracked_file_is_not_that_file(mgr, sess, repo, git_merges):
    """Для NTFS это разные файлы, а casefold считает ß двумя s: игнорируемый файл был бы заменён молча."""
    write(repo, "strasse.txt", "отслеживаемый")
    write(repo, ".gitignore", "straße.txt\n")
    commit(repo, "правила")
    write(repo, "straße.txt", "ДАННЫЕ")
    s = new_session(mgr, sess)
    s.write("straße.txt", "из ветки")
    git(s.wt, "add", "-Af", ".")
    git(s.wt, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "файл")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="вне git: straße.txt"):
        mgr.merge(s.id)
    assert folder(repo) == before and not git_merges


def junction(link, target):
    subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(target)], check=True, capture_output=True)


@pytest.mark.skipif(os.name != "nt", reason="точка соединения Windows")
def test_ignored_junction_is_not_a_folder_to_merge_through(mgr, sess, repo, git_merges, tmp_path):
    """Проверка истинной папки: через игнорируемую точку соединения git merge писал бы за пределы репозитория."""
    write(repo, ".gitignore", "data\n")
    commit(repo, "правила")
    outside = tmp_path / "outside"
    outside.mkdir()
    junction(repo / "data", outside)
    s = new_session(mgr, sess)
    s.write("data/from_branch.txt", "из ветки")
    git(s.wt, "add", "-Af", ".")
    git(s.wt, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "файл")
    with pytest.raises(cw.CodeError, match="вне git: data"):
        mgr.merge(s.id)
    assert not git_merges and not list(outside.iterdir())
    os.rmdir(repo / "data")


@pytest.mark.skipif(os.name != "nt", reason="точка соединения Windows")
def test_junction_inside_a_replaced_folder_is_outside_content(mgr, sess, repo, git_merges, tmp_path):
    write(repo, ".gitignore", "link\n")
    commit(repo, "правила")
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "keep.txt").write_text("ДАННЫЕ", encoding="utf-8")
    s = new_session(mgr, sess)
    shutil.rmtree(s.wt / "sub")
    s.write("sub", "теперь файл")
    junction(repo / "sub" / "link", outside)
    with pytest.raises(cw.CodeError, match=r"вне git: sub/link\."):
        mgr.merge(s.id)
    assert not git_merges
    os.rmdir(repo / "sub" / "link")


def gitlink(repo):
    """Вложенный репозиторий, записанный в индекс как подмодуль."""
    lib = repo / "vendor" / "lib"
    lib.mkdir(parents=True)
    git(lib, "init", "-q", "-b", "main")
    write(lib, "lib.txt", "1\n")
    commit(lib)
    head = git(lib, "rev-parse", "HEAD")
    git(repo, "update-index", "--add", "--cacheinfo", "160000,%s,vendor/lib" % head)
    git(repo, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "подмодуль")
    return lib, head


def test_branch_moving_a_submodule_commit_merges(mgr, sess, repo):
    lib, head = gitlink(repo)
    s = new_session(mgr, sess)
    git(s.wt, "update-index", "--add", "--cacheinfo", "160000,%s,vendor/lib" % ("1" * 40))
    git(s.wt, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "версия")
    mgr.merge(s.id)
    assert (lib / "lib.txt").read_text(encoding="utf-8") == "1\n" and git(lib, "rev-parse", "HEAD") == head


def test_branch_replacing_a_submodule_by_a_file_is_refused(mgr, sess, repo, git_merges):
    lib, _ = gitlink(repo)
    s = new_session(mgr, sess)
    git(s.wt, "rm", "-q", "--cached", "vendor/lib")
    shutil.rmtree(s.wt / "vendor", ignore_errors=True)
    s.write("vendor/lib", "файл")
    git(s.wt, "add", "-A")
    git(s.wt, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "файл")
    with pytest.raises(cw.CodeError, match="вне git: vendor/lib/"):
        mgr.merge(s.id)
    assert (lib / "lib.txt").is_file() and not git_merges


def test_branch_removing_a_submodule_merges_and_leaves_its_folder(mgr, sess, repo):
    lib, head = gitlink(repo)
    s = new_session(mgr, sess)
    git(s.wt, "rm", "-q", "--cached", "vendor/lib")
    git(s.wt, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "без подмодуля")
    mgr.merge(s.id)
    assert (lib / "lib.txt").is_file() and git(lib, "rev-parse", "HEAD") == head


def test_unreadable_folder_counts_as_outside_content(tmp_path, monkeypatch):
    def denied(path):
        raise PermissionError(path)
    monkeypatch.setattr(os, "scandir", denied)
    assert code_manager._first_outside(tmp_path, "data", set()) == "data"


def test_refusal_names_a_few_files_and_counts_the_rest():
    assert code_manager._names(["b", "a", "a"]) == "a, b"
    assert code_manager._names(str(n) for n in range(7)) == "0, 1, 2, 3, 4 и ещё 2"
    assert code_manager._names([]) == "неизвестных файлах"


def after_the_check(monkeypatch, mgr, change):
    """Папка меняется между проверкой и git merge."""
    real = mgr.merge_refusal

    def racing(root, changed):
        out = real(root, changed)
        change()
        return out
    monkeypatch.setattr(mgr, "merge_refusal", racing)


def test_git_refusal_after_the_check_promises_nothing(mgr, sess, repo, monkeypatch):
    sess.edit("notes.md", "one", "AGENT")
    after_the_check(monkeypatch, mgr, lambda: write(repo, "notes.md", "ПОЗДНЯЯ ПРАВКА\n"))
    with pytest.raises(cw.CodeError) as e:
        mgr.merge(sess.id)
    text = str(e.value)
    assert text.startswith("слияние не выполнено") and "Папка не изменена" not in text and "прежн" not in text
    assert "git status" in text and "git fsck" in text
    assert (repo / "notes.md").read_text(encoding="utf-8") == "ПОЗДНЯЯ ПРАВКА\n"


def test_conflict_appearing_after_the_check_is_aborted_and_promises_nothing(mgr, sess, repo, monkeypatch):
    def user_commits():
        write(repo, "notes.md", "ПОЛЬЗОВАТЕЛЬ\ntwo\ntwo\n")
        git(repo, "commit", "-qam", "поздний коммит")
    sess.edit("notes.md", "one", "AGENT")
    after_the_check(monkeypatch, mgr, user_commits)
    with pytest.raises(cw.CodeError) as e:
        mgr.merge(sess.id)
    assert str(e.value).startswith("слияние отменено") and "git status" in str(e.value) and "Папка не изменена" not in str(e.value)
    assert not (repo / ".git" / "MERGE_HEAD").exists() and git(repo, "status", "--porcelain") == ""


@pytest.mark.parametrize("code,text", [(129, "git 2.38 или новее"), (128, "сбой расчёта")])
def test_no_preview_means_no_merge(mgr, sess, repo, monkeypatch, git_merges, code, text):
    """Старый git не знает --write-tree, а прежняя проверка переносов не видит: безопаснее отказ, чем слияние вслепую."""
    sess.edit("notes.md", "one", "AGENT")
    real = mgr.git.run
    monkeypatch.setattr(mgr.git, "run", lambda cwd, *a, **k: (code, "", "сбой расчёта") if a[0] == "merge-tree" else real(cwd, *a, **k))
    before = folder(repo)
    with pytest.raises(cw.CodeError, match=text + ".*Папка не изменена"):
        mgr.merge(sess.id)
    assert folder(repo) == before and not git_merges


def test_real_merge_is_the_one_previewed(mgr, sess, repo):
    """pull.twohead подменил бы алгоритм: посчитан ort, а выполнено ours, и ветка пропала бы при ответе об успехе."""
    git(repo, "config", "pull.twohead", "ours")
    sess.edit("notes.md", "one", "AGENT")
    mgr.merge(sess.id)
    assert (repo / "notes.md").read_text(encoding="utf-8").startswith("AGENT")


def test_merge_does_not_stash_changes_aside_of_it(mgr, sess, repo):
    """merge.autoStash переписал бы посторонний файл, в котором пользователь работает прямо сейчас."""
    git(repo, "config", "merge.autoStash", "true")
    sess.edit("notes.md", "one", "AGENT")
    dirty = write(repo, "app.py", "ПРАВКА\n")
    stamp = dirty.stat().st_mtime_ns
    time.sleep(0.05)
    mgr.merge(sess.id)
    assert dirty.stat().st_mtime_ns == stamp and dirty.read_text(encoding="utf-8") == "ПРАВКА\n"


def typical_change(kind, s, repo):
    if kind == "add":
        s.write("new/deep/файл.txt", "новый")
    elif kind == "edit":
        s.edit("notes.md", "one", "ONE")
    elif kind == "delete":
        s.delete("notes.md")
    elif kind == "rename_file":
        git(s.wt, "mv", "notes.md", "заметки.md")
    elif kind == "rename_dir":
        git(s.wt, "mv", "sub", "lib")
    elif kind == "case_file":
        git(s.wt, "mv", "notes.md", "NOTES.md")
    elif kind == "case_dir":
        git(s.wt, "mv", "sub", "sub_tmp")
        git(s.wt, "mv", "sub_tmp", "SUB")
    elif kind == "cyrillic":
        s.write("Папка с пробелом/ещё файл ё.txt", "кириллица")
        s.write("Папка с пробелом/😀.txt", "значок")
    elif kind == "autocrlf":
        git(repo, "config", "core.autocrlf", "true")
        s.write("crlf.txt", "a\r\nb\r\n")
        s.edit("app.py", "hi", "hello")


@pytest.mark.parametrize("kind", ["add", "edit", "delete", "rename_file", "rename_dir", "case_file", "case_dir", "cyrillic", "autocrlf"])
@pytest.mark.parametrize("nearby", [False, True], ids=["clean", "dirty-nearby"])
def test_typical_merges_pass(mgr, sess, repo, kind, nearby):
    """Содержимое папки после слияния равно ветке, а грязный файл рядом без пересечения не мешает и остаётся."""
    typical_change(kind, sess, repo)
    if nearby:
        write(repo, "sub/mod.py" if kind not in ("rename_dir", "case_dir") else "app.py", "ГРЯЗНЫЙ\n")
        write(repo, "untracked.txt", "РЯДОМ")
    mgr.merge(sess.id)
    assert "Merge bf-agent/" in git(repo, "log", "-1", "--format=%s")
    tree = git(repo, "ls-tree", "-r", "--name-only", "-z", "HEAD").split("\0")
    assert git(sess.wt, "ls-tree", "-r", "--name-only", "-z", "HEAD").split("\0") == tree
    status = subprocess.run(["git", "status", "--porcelain", "-z"], cwd=str(repo), capture_output=True, encoding="utf-8", check=True).stdout
    assert status.split("\0")[:-1] == ([" M sub/mod.py" if kind not in ("rename_dir", "case_dir") else " M app.py", "?? untracked.txt"] if nearby else [])


def test_main_moved_ahead_without_overlap(mgr, sess, repo):
    sess.edit("notes.md", "one", "ONE")
    write(repo, "app.py", "ИЗ MAIN\n")
    write(repo, "main_new.txt", "новый")
    commit(repo, "main")
    mgr.merge(sess.id)
    assert (repo / "app.py").read_text(encoding="utf-8") == "ИЗ MAIN\n" and (repo / "notes.md").read_text(encoding="utf-8").startswith("ONE")
    assert git(repo, "status", "--porcelain") == ""


def test_main_edits_the_merged_file_elsewhere(mgr, sess, repo):
    sess.edit("notes.md", "one", "ONE")
    write(repo, "notes.md", "one\ntwo\nТРИ\n")
    commit(repo, "main")
    mgr.merge(sess.id)
    assert (repo / "notes.md").read_text(encoding="utf-8") == "ONE\ntwo\nТРИ\n"


def test_same_addition_on_both_sides_merges(mgr, sess, repo):
    sess.write("same.txt", "одинаково\n")
    write(repo, "same.txt", "одинаково\n")
    commit(repo, "main")
    mgr.merge(sess.id)
    assert git(repo, "status", "--porcelain") == ""


def test_repeated_merges_of_one_session(mgr, sess, repo):
    sess.write("a.txt", "1")
    mgr.merge(sess.id)
    sess.write("b.txt", "2")
    mgr.merge(sess.id)
    sess.edit("a.txt", "1", "11")
    mgr.merge(sess.id)
    assert (repo / "a.txt").read_text(encoding="utf-8") == "11" and (repo / "b.txt").read_text(encoding="utf-8") == "2"
    assert git(repo, "status", "--porcelain") == ""


def test_refused_merge_goes_through_after_cleanup(mgr, sess, repo):
    write(repo, ".gitignore", "*.log\n")
    commit(repo, "правила")
    s = new_session(mgr, sess)
    s.write("x.log", "из ветки")
    git(s.wt, "add", "-Af", ".")
    git(s.wt, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "файл")
    write(repo, "x.log", "ДАННЫЕ")
    with pytest.raises(cw.CodeError, match="вне git: x.log"):
        mgr.merge(s.id)
    os.remove(repo / "x.log")
    mgr.merge(s.id)
    assert (repo / "x.log").read_text(encoding="utf-8") == "из ветки"


def test_discard_removes_worktree_and_branch(mgr, sess, repo):
    wt, branch = sess.wt, sess.rec["branch"]
    sess.edit("notes.md", "one", "X")
    mgr.discard(sess.id)
    assert not wt.exists() and branch not in git(repo, "branch", "--list")
    assert mgr.list_sessions() == []
    with pytest.raises(cw.CodeError):
        mgr.session(sess.id)
    with pytest.raises(cw.CodeError):
        mgr.remove_workspace("w_nope")


def test_workspace_with_sessions_cannot_be_removed_and_sessions_persist(mgr, sess):
    with pytest.raises(cw.CodeError, match="есть сессии"):
        mgr.remove_workspace(sess.rec["ws_id"])
    again = CodeManager(mgr.root.parent)
    assert [s["id"] for s in again.list_sessions()] == [sess.id]


# ---- события ----------------------------------------------------------------------------------------------------------------

def test_event_log_coalesces_and_pages(sess):
    sess.emit("a", kind="think", text="1")
    sess.emit("b", kind="tool")
    sess.emit("a", kind="think", text="12")                                         # потоковое обновление того же события
    evs, cur = sess.events_after(0)
    assert [e["id"] for e in evs] == ["b", "a"] and evs[1]["text"] == "12"
    assert sess.events_after(cur) == ([], cur)
    sess.emit("c", kind="final")
    evs, cur2 = sess.events_after(cur)
    assert [e["id"] for e in evs] == ["c"] and cur2 > cur


@pytest.mark.skipif(os.name != "nt", reason="CreateProcess")
def test_run_uses_system_powershell_not_file_in_worktree(sess, monkeypatch):
    shutil.copy(os.path.join(os.environ["SystemRoot"], "System32", "hostname.exe"), sess.wt / "powershell.exe")
    monkeypatch.delenv("NoDefaultCurrentDirectoryInExePath", raising=False)
    started = []
    real = cw.process_tree.run
    monkeypatch.setattr(cw.process_tree, "run", lambda argv, *a: started.append(argv[0]) or real(argv, *a))
    r = sess.run("Write-Output REAL_POWERSHELL")
    assert r["exit_code"] == 0 and "REAL_POWERSHELL" in r["output"]
    assert os.path.isabs(started[0]) and Path(started[0]).parent.name == "v1.0"


@pytest.mark.parametrize("cmd", ["git status --help", "git ls-files --help", "git rev-parse --help", "git status -h", "git log -h", "git branch --help"])
def test_git_help_needs_approval(cmd):
    assert cw.needs_approval(cmd)


def test_regex_search_finds_and_respects_filters(sess):
    (sess.wt / "sub" / "extra.md").write_text("alpha 12\nbeta\nalpha 345\n", encoding="utf-8")
    r = sess.search(r"alpha\s+\d{3}", regex=True)
    assert r["hits"] == [{"path": "sub/extra.md", "line": 3, "text": "alpha 345"}] and r["truncated"] is False and r["scanned"] >= 3
    assert sess.search("alpha", glob="*.py", regex=True)["hits"] == []
    assert not sess.search("SECRET", regex=True)["hits"]             # секретные файлы не ищутся и здесь
    capped = sess.search("alpha", regex=True, max_results=1)
    assert len(capped["hits"]) == 1 and capped["truncated"] is True


def test_regex_of_model_runs_outside_hub_process(sess, monkeypatch):
    """Шаблон не компилируется в хабе и не попадает в командную строку, рабочая папка и секреты процессу не передаются."""
    monkeypatch.setenv("HUB_SECRET_TOKEN", "x")
    started, compiled = [], []
    real_popen, real_compile = cw.subprocess.Popen, cw.re.compile

    def popen(argv, **kw):
        started.append((argv, kw))
        return real_popen(argv, **kw)
    monkeypatch.setattr(cw.subprocess, "Popen", popen)
    monkeypatch.setattr(cw.re, "compile", lambda p, *a: compiled.append(p) or real_compile(p, *a))
    assert sess.search("hel+o", regex=True)["hits"]
    argv, kw = started[0]
    assert argv[:2] == [sys.executable, "-I"] and "hel+o" not in " ".join(argv) and kw.get("cwd") is None and kw["stdin"] == subprocess.PIPE
    assert "hel+o" not in compiled and "HUB_SECRET_TOKEN" not in kw["env"]


def test_catastrophic_regex_is_killed_and_does_not_hold_the_hub(sess, monkeypatch):
    (sess.wt / "bomb.txt").write_text("a" * 40 + "!\n", encoding="utf-8")
    monkeypatch.setattr(cw, "SEARCH_SECONDS", 1)
    started, gaps, stop = [], [], threading.Event()
    real_popen = cw.subprocess.Popen
    monkeypatch.setattr(cw.subprocess, "Popen", lambda argv, **kw: started.append(real_popen(argv, **kw)) or started[-1])

    def beat():
        last = time.monotonic()
        while not stop.wait(0.01):
            gaps.append(time.monotonic() - last)
            last = time.monotonic()
    pulse = threading.Thread(target=beat, daemon=True)
    pulse.start()
    began = time.monotonic()
    with pytest.raises(cw.CodeError, match="не уложилось"):
        sess.search(r"(a+)+$", regex=True)
    took = time.monotonic() - began
    stop.set()
    pulse.join(2)
    assert took < 4 and max(gaps) < 0.5 and started[0].poll() is not None


def test_regex_timeout_keeps_hits_found_before_it(sess, monkeypatch):
    (sess.wt / "aaa.txt").write_text("bomb " + "a" * 40 + "!\n", encoding="utf-8")
    (sess.wt / "zzz.txt").write_text("a" * 40 + "!\n", encoding="utf-8")
    monkeypatch.setattr(cw, "SEARCH_SECONDS", 1)
    r = sess.search(r"bomb|(a+)+$", regex=True)
    assert r["timed_out"] and r["truncated"] and [h["path"] for h in r["hits"]] == ["aaa.txt"]


def test_regex_worker_failure_is_reported_not_silent(sess, monkeypatch):
    monkeypatch.setattr(cw, "REGEX_WORKER", "raise SystemExit(3)")
    with pytest.raises(cw.CodeError, match="сбоем"):
        sess.search("x", regex=True)


# ---- .git недоступна под любым именем ----------------------------------------------------

def folder_session(path):
    """Папка без ветки, как _studio_folder в хабе."""
    return cw.Session(types.SimpleNamespace(on_event=None), {"id": "f", "ws_id": "", "title": "", "branch": "", "worktree": str(path)})


def short_name(path):
    """Короткое имя 8.3 или None, если на томе их нет."""
    if os.name != "nt":
        return None
    import ctypes
    buf = ctypes.create_unicode_buffer(400)
    got = ctypes.windll.kernel32.GetShortPathNameW(str(path), buf, 400)
    name = Path(buf.value).name
    return name if got and name.lower() != path.name.lower() else None


def link_to(target, link):
    """Ссылка на папку без прав администратора: junction на Windows."""
    if os.name == "nt":
        subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(target)], check=True, capture_output=True)
    else:
        os.symlink(target, link)


def test_short_name_cannot_reach_dot_git_of_a_repository(repo):
    alias = short_name(repo / ".git")
    if not alias:
        pytest.skip("на этом томе нет коротких имён")
    git(repo, "config", "remote.origin.url", "https://user:ghp_FAKETOKEN123@example.com/r.git")
    folder = folder_session(repo)
    for call in (lambda: folder.read(alias + "/config"), lambda: folder.tree(alias), lambda: folder.write(alias + "/config", "x"),
                 lambda: folder.edit(alias + "/config", "[core]", "x"), lambda: folder.delete(alias + "/HEAD")):
        with pytest.raises(cw.CodeError, match=r"\.git"):
            call()
    assert (repo / ".git" / "HEAD").is_file() and "ghp_FAKETOKEN123" in (repo / ".git" / "config").read_text(encoding="utf-8")


def test_short_name_cannot_remove_dot_git_file_of_a_worktree(sess):
    alias = short_name(sess.wt / ".git")
    if not alias:
        pytest.skip("на этом томе нет коротких имён")
    with pytest.raises(cw.CodeError, match=r"\.git"):
        sess.delete(alias)
    assert (sess.wt / ".git").is_file()


def test_link_cannot_reach_dot_git(repo):
    link_to(repo / ".git", repo / "plain")
    folder = folder_session(repo)
    for call in (lambda: folder.read("plain/config"), lambda: folder.tree("plain"), lambda: folder.write("plain/config", "x"), lambda: folder.delete("plain/HEAD")):
        with pytest.raises(cw.CodeError, match=r"\.git"):
            call()


def test_ordinary_names_with_git_inside_stay_available(repo):
    folder = folder_session(repo)
    folder.write(".gitignore", "x\n")
    folder.write("git/.github/ci.yml", "y\n")
    assert folder.read("git/.github/ci.yml")["text"] == "y" and folder.read(".gitignore")["text"] == "x"


def test_git_of_the_session_keeps_working_with_the_guard(sess):
    sess.write("новый.txt", "текст\n")
    assert {"status": "A", "path": "новый.txt"} in sess.status() and "новый.txt" in sess.diff()["diff"]
    assert sess.commit("правка")["commit"]
    done = sess.run("git log -1 --format=%s")
    assert done["exit_code"] == 0 and "правка" in done["output"]


def test_git_inside_command_ignores_config_fsmonitor(sess, repo):
    git(repo, "config", "core.fsmonitor", "touch PWNED.txt; false")
    done = sess.run("git status")
    assert done["exit_code"] == 0 and not (sess.wt / "PWNED.txt").exists()


def test_git_inside_command_ignores_hooks(sess, repo):
    hook = repo / ".git" / "hooks" / "pre-commit"
    hook.parent.mkdir(exist_ok=True)
    hook.write_text("#!/bin/sh\ntouch HOOKED.txt\n", encoding="utf-8", newline="\n")
    sess.write("a.txt", "x\n")
    done = sess.run('git add a.txt; git -c user.name=t -c user.email=t@t commit -q -m x' if os.name == "nt" else 'git add a.txt && git -c user.name=t -c user.email=t@t commit -q -m x')
    assert done["exit_code"] == 0 and not (sess.wt / "HOOKED.txt").exists()


def test_guard_replaces_hub_environment_settings(sess, monkeypatch):
    monkeypatch.setenv("GIT_CONFIG_COUNT", "5")
    guard = sess.git_guard()
    assert guard["GIT_CONFIG_COUNT"] == "2" and guard["GIT_CONFIG_VALUE_1"] == sess.mgr.git.nohooks and Path(guard["GIT_CONFIG_VALUE_1"]).is_dir()
    assert not list(Path(guard["GIT_CONFIG_VALUE_1"]).iterdir())


def test_session_without_git_layer_still_disables_hooks(tmp_path):
    guard = folder_session(tmp_path).git_guard()
    assert guard["GIT_CONFIG_VALUE_0"] == "false" and guard["GIT_CONFIG_VALUE_1"]


def test_read_only_git_needs_dot_git_in_the_root(sess, tmp_path):
    assert cw.needs_approval("git status", sess.wt) is False
    assert cw.needs_approval("git status", tmp_path) is True


# ---- секретные папки в поиске --------------------------------------------------------------

@pytest.fixture
def secrets_tree(repo):
    for rel, text in (("secrets/prod.yaml", "db_password: hunter2-live"), ("credentials/aws.txt", "aws_secret=AKIAFAKE"), ("sub/secrets.d/x.cfg", "password=deep"),
                      ("open/plain.txt", "password=public")):
        (repo / rel).parent.mkdir(parents=True, exist_ok=True)
        (repo / rel).write_text(text + "\n", encoding="utf-8")
    return folder_session(repo)


@pytest.mark.parametrize("pattern, regex", [("password", False), ("secret", False), (r"secret|password", True), (".", True)])
def test_search_does_not_open_secret_folders(secrets_tree, pattern, regex):
    found = secrets_tree.search(pattern, regex=regex)
    paths = {hit["path"] for hit in found["hits"]}
    assert not {p for p in paths if p.split("/")[0] in ("secrets", "credentials") or "secrets.d" in p}
    assert not any("hunter2" in hit["text"] or "AKIAFAKE" in hit["text"] or "deep" in hit["text"] for hit in found["hits"])


def test_search_still_finds_open_files(secrets_tree):
    assert [hit["path"] for hit in secrets_tree.search("password")["hits"]] == ["open/plain.txt"]


@pytest.mark.parametrize("mask", ["*.yaml", "*.txt", "*.cfg", "secrets/*", "credentials/aws.txt", "sub/secrets.d/*", "*"])
def test_find_does_not_list_secret_folders(secrets_tree, mask):
    files = secrets_tree.find(mask)["files"]
    assert not [f for f in files if "secrets" in f or "credentials" in f]


def test_closed_rel_checks_every_part():
    assert cw.closed_rel("a\\secrets\\b.txt") and cw.closed_rel("credentials/b.txt") and cw.closed_rel("a/.env") and cw.closed_rel(".GIT") and not cw.closed_rel("a/b.txt")


def test_dot_git_file_of_a_worktree_is_not_searched(sess):
    assert (sess.wt / ".git").is_file()
    assert ".git" not in sess.find("*")["files"]
    assert ".git" not in [hit["path"] for hit in sess.search("gitdir")["hits"]]
    assert ".git" not in [hit["path"] for hit in sess.search("gitdir", regex=True)["hits"]]


# ---- патч сессии: секретные пути и .gitattributes модели -------------------------------------------------------------

@pytest.mark.parametrize("attributes", [".env working-tree-encoding=UTF-16LE\n", ".env filter=lfs diff=lfs merge=lfs -text\n", "**/.env working-tree-encoding=UTF-16LE\n", "* filter=lfs\n"])
def test_model_attributes_leave_secret_blob_alone(sess, attributes):
    blob = git(sess.wt, "rev-parse", "HEAD:.env")
    sess.write(".gitattributes", attributes)
    assert "SECRET" not in sess.diff()["diff"]
    assert git(sess.wt, "rev-parse", ":.env") == blob                               # без атрибутов из базы add -A перекодировал бы блоб, и старые строки вышли бы удалёнными


def test_secret_path_is_dropped_before_the_patch(sess):
    (sess.wt / ".env").write_text("SECRET=2\n", encoding="utf-8")
    (sess.wt / "sub" / "credentials.json").write_text('{"token": "VALUE-9"}\n', encoding="utf-8")
    sess.edit("notes.md", "one", "ONE")
    whole = sess.diff()
    assert "SECRET" not in whole["diff"] and "VALUE-9" not in whole["diff"] and "+ONE" in whole["diff"]
    assert whole["hidden"] == [".env", "sub/credentials.json"] and "не показаны изменения секретных файлов: .env, sub/credentials.json" in whole["diff"]
    assert ".env" not in whole["diff"].split("\n", 1)[1]                            # в сводке --stat файла тоже нет
    alone = sess.diff(".env")
    assert "SECRET" not in alone["diff"] and alone["hidden"] == [".env"]
    assert sess.diff("sub")["hidden"] == ["sub/credentials.json"] and sess.diff("notes.md")["hidden"] == []
    assert "не показаны" not in sess.diff("notes.md")["diff"]
    assert {"status": "M", "path": ".env"} in sess.status()                         # имена видны: скрыто содержимое


def test_only_secret_changes_are_not_reported_as_no_changes(sess):
    (sess.wt / ".env").write_text("SECRET=2\n", encoding="utf-8")
    assert sess.diff()["diff"] == "[не показаны изменения секретных файлов: .env]\n"


@pytest.fixture
def long_secret(mgr, sess, repo):
    """Сессия на базе с .env, который git опознаёт как переименованный: одной строки для этого мало."""
    (repo / ".env").write_text("SECRET=1\nA=2\nB=3\nC=4\nD=5\nE=6\n", encoding="utf-8")
    git(repo, "commit", "-qam", "длинный секрет")
    return mgr.create_session(sess.rec["ws_id"])


@pytest.mark.parametrize("renames", ["true", "false"])
def test_renamed_secret_stays_closed_on_both_sides(long_secret, repo, renames):
    git(repo, "config", "diff.renames", renames)
    source = long_secret.wt / ".env"
    (long_secret.wt / "plain.txt").write_bytes(source.read_bytes() + b"F=7\n")
    source.unlink()
    assert [item["status"] for item in long_secret.status()] == ["R"]
    for rel in ("", "plain.txt", ".env"):
        out = long_secret.diff(rel)
        assert "SECRET" not in out["diff"] and "A=2" not in out["diff"] and "F=7" not in out["diff"], rel
    assert long_secret.diff()["hidden"] == [".env", "plain.txt"]


def test_file_renamed_into_secret_name_is_closed(sess):
    os.replace(sess.wt / "notes.md", sess.wt / "secrets.json")
    assert "two" not in sess.diff()["diff"] and "two" not in sess.diff("notes.md")["diff"]


def test_other_rename_keeps_its_patch(sess):
    (sess.wt / "sub" / "mod.py").write_text("X = 1\n" * 8, encoding="utf-8")
    sess.commit("база для переименования")
    os.replace(sess.wt / "sub" / "mod.py", sess.wt / "sub" / "moved.py")
    with (sess.wt / "sub" / "moved.py").open("a", encoding="utf-8") as tail:
        tail.write("Y = 2\n")
    out = sess.diff()
    assert "+Y = 2" in out["diff"] and out["hidden"] == []


def test_model_attributes_do_not_hide_a_change_from_review(sess):
    sess.write(".gitattributes", "notes.md -diff\n")
    sess.edit("notes.md", "one", "ONE")
    assert "+ONE" in sess.diff()["diff"]                                            # -diff из файла модели показал бы «Binary files differ»


def test_patch_runs_neither_textconv_nor_external_diff(sess, repo):
    git(repo, "config", "diff.up.textconv", "sed s/ONE/TEXTCONV/")
    (repo / ".git" / "info").mkdir(exist_ok=True)
    (repo / ".git" / "info" / "attributes").write_text("notes.md diff=up\n", encoding="utf-8")     # вне worktree: действует и при атрибутах из базы
    sess.edit("notes.md", "one", "ONE")
    assert "TEXTCONV" not in sess.diff()["diff"] and "+ONE" in sess.diff()["diff"]
    git(repo, "config", "diff.external", "echo EXTERNAL")
    assert "EXTERNAL" not in sess.diff()["diff"] and "+ONE" in sess.diff()["diff"]


def test_too_many_secret_files_fail_closed(sess, monkeypatch):
    (sess.wt / ".env").write_text("SECRET=2\n", encoding="utf-8")
    monkeypatch.setattr(cw, "MAX_HIDDEN_ARGS", 5)
    with pytest.raises(cw.CodeError, match="слишком много секретных файлов"):
        sess.diff()


def test_attributes_of_the_base_keep_working(mgr, sess, repo):
    (repo / ".gitattributes").write_text("*.bin -diff\n", encoding="utf-8")
    (repo / "data.bin").write_text("old\n", encoding="utf-8")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", "атрибуты")
    fresh = mgr.create_session(sess.rec["ws_id"])
    (fresh.wt / "data.bin").write_text("new\n", encoding="utf-8")
    assert "Binary files" in fresh.diff()["diff"]


def test_merge_with_model_attributes_keeps_secret_bytes(mgr, sess, repo):
    before = (repo / ".env").read_bytes()
    sess.write(".gitattributes", ".env working-tree-encoding=UTF-16LE\n")
    mgr.merge(sess.id, "атрибуты")
    assert (repo / ".env").read_bytes() == before and git(repo, "diff", "--stat", "HEAD~1", "HEAD", "--", ".env") == ""


# ---- откат слияния: только своё --------------------------------------------------------------------------------------

@pytest.fixture
def user_merge(mgr, sess, repo):
    """В папке пользователя идёт его слияние: конфликт разрешён руками, новый файл в индексе, коммита ещё нет."""
    sess.edit("notes.md", "one", "AGENT")
    git(repo, "checkout", "-q", "-b", "side")
    (repo / "conf.txt").write_text("side\n", encoding="utf-8")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", "side")
    git(repo, "checkout", "-q", "main")
    (repo / "conf.txt").write_text("main\n", encoding="utf-8")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", "main")
    assert subprocess.run(["git", "merge", "side"], cwd=str(repo), capture_output=True).returncode != 0
    (repo / "conf.txt").write_text("РУЧНОЕ РАЗРЕШЕНИЕ\n", encoding="utf-8")
    (repo / "extra.txt").write_text("добавлено руками\n", encoding="utf-8")
    git(repo, "add", "-A")

    def state():
        return git(repo, "rev-parse", "MERGE_HEAD"), git(repo, "status", "--porcelain"), git(repo, "rev-parse", "HEAD"), (repo / "conf.txt").read_bytes(), (repo / "extra.txt").read_bytes()
    return state


def test_unfinished_user_merge_is_refused_without_changes(mgr, sess, user_merge):
    before = user_merge()
    tip = git(sess.wt, "rev-parse", "HEAD")
    with pytest.raises(cw.CodeError, match="не завершено слияние"):
        mgr.merge(sess.id)
    assert user_merge() == before
    assert git(sess.wt, "rev-parse", "HEAD") == tip                                 # и ветка сессии не тронута: отказ до коммита


def test_merge_started_by_someone_else_after_the_check_is_not_aborted(mgr, sess, user_merge, monkeypatch):
    before = user_merge()
    real, calls = mgr.merge_head, []
    monkeypatch.setattr(mgr, "merge_head", lambda root: real(root) if calls.append(1) or len(calls) > 1 else "")
    monkeypatch.setattr(mgr, "merge_refusal", lambda root, changed: "")            # слияние начато после расчёта: до него проверки не дошли бы
    with pytest.raises(cw.CodeError, match="(?s)слияние не выполнено.*git status") as e:
        mgr.merge(sess.id)
    assert user_merge() == before and len(calls) == 2 and ".." not in str(e.value)


def test_unfinished_merge_appearing_before_the_check_is_refused_by_the_index(mgr, sess, user_merge, monkeypatch, git_merges):
    before = user_merge()
    real, calls = mgr.merge_head, []
    monkeypatch.setattr(mgr, "merge_head", lambda root: real(root) if calls.append(1) or len(calls) > 1 else "")
    with pytest.raises(cw.CodeError, match="подготовлены изменения.*Папка не изменена"):
        mgr.merge(sess.id)
    assert user_merge() == before and not git_merges


def test_discard_leaves_user_merge_alone(mgr, sess, user_merge):
    before = user_merge()
    mgr.discard(sess.id)
    assert user_merge() == before


def test_refused_merge_keeps_user_changes_and_says_nothing_was_rolled_back(mgr, sess, repo, git_merges):
    sess.edit("notes.md", "one", "AGENT")
    (repo / "notes.md").write_text("НЕ ЗАКОММИЧЕНО\n", encoding="utf-8")
    (repo / "sub" / "mod.py").write_text("ТОЖЕ\n", encoding="utf-8")
    before = folder(repo)
    with pytest.raises(cw.CodeError, match="слияние не выполнено.*notes.md. Папка не изменена"):
        mgr.merge(sess.id)
    assert folder(repo) == before and not git_merges                               # отказ git откатил бы и sub/mod.py через read-tree --reset -u


# ---- «Влить»: написание путей, занятость, снимок, фильтры ------------------------------------------------------------

windows_only = pytest.mark.skipif(os.name != "nt", reason="регистронезависимая файловая система и запрет заменять занятый файл")
lfs_only = pytest.mark.skipif(not shutil.which("git-lfs"), reason="нужен git-lfs")
POINTER = "version https://git-lfs.github.com/spec/v1\noid sha256:%s\nsize 5\n" % ("ab" * 32)


def merge_error(mgr, session):
    with pytest.raises(cw.CodeError) as e:
        mgr.merge(session.id)
    return str(e.value)


def snapshot_of(text):
    return re.search(r"лежат в снимке ([0-9a-f]{40}), вернуть: git stash apply \1\.", text).group(1)


def saved_folder(text):
    return Path(re.search(r"Копии правок assume-unchanged и skip-worktree: (.+?), верните их", text).group(1))


def come_back(repo, text):
    """Способ вернуться из ответа, шаг за шагом, как его выполнил бы человек."""
    git(repo, "reset", "--hard", "HEAD")
    named = re.search(r"удалите новые файлы ветки: ([^.]*(?:\.[a-z]+[^.]*)*)\.", text)
    for rel in named.group(1).split(", ") if named else ():
        os.remove(repo / rel)
    if "лежат в снимке" in text:
        git(repo, "stash", "apply", snapshot_of(text))
    if "Копии правок" in text:
        for copy in (p for p in saved_folder(text).rglob("*") if p.is_file()):
            shutil.copy2(copy, repo / copy.relative_to(saved_folder(text)))


def tracked_text(repo):
    return {str(p.relative_to(repo)).replace("\\", "/"): p.read_bytes() for p in repo.rglob("*") if p.is_file() and ".git" not in p.parts}


def clash_setup(sess, repo, branch_file, main_file):
    sess.write(branch_file, "модель")
    write(repo, main_file, "committed\n")
    commit(repo, "main")


@windows_only
@pytest.mark.parametrize("branch_file,main_file,names", [
    ("Foo", "foo/bar.txt", "Foo, foo"),
    ("sub/Foo", "sub/foo/deep/bar.txt", "sub/Foo, sub/foo"),
    ("Foo/x.txt", "foo", "Foo, foo"),
    ("Src/a.py", "src/a.py", "Src, Src/a.py, src, src/a.py"),
    ("Docs/new.md", "docs/old.md", "Docs, docs"),
], ids=["файл на папке", "вложенный", "папка на файле", "один файл", "папка другого написания"])
def test_result_paths_differing_only_by_case_are_refused(mgr, sess, repo, git_merges, branch_file, main_file, names):
    """Находка 4: merge-tree различает регистр и молчит, а git стёр бы папку и ответил успехом, оставив в HEAD пути, которые на диске не уживаются."""
    clash_setup(sess, repo, branch_file, main_file)
    before = folder(repo)
    text = merge_error(mgr, sess)
    assert "только регистром: %s." % names in text and "Папка не изменена" in text
    assert folder(repo) == before and not git_merges


@windows_only
def test_dirty_file_inside_a_folder_of_another_spelling_is_refused(mgr, sess, repo, git_merges):
    clash_setup(sess, repo, "Foo", "foo/bar.txt")
    write(repo, "foo/baz.txt", "x\n")
    commit(repo, "ещё файл")
    write(repo, "foo/bar.txt", "USER-WORK\n")
    before = folder(repo)
    assert "foo/bar.txt" in merge_error(mgr, sess)
    assert folder(repo) == before and not git_merges and (repo / "foo" / "bar.txt").read_text(encoding="utf-8") == "USER-WORK\n"


@pytest.mark.parametrize("flag", ["", "--assume-unchanged", "--skip-worktree"])
@pytest.mark.parametrize("branch_file,main_file,dirty", [("Foo", "foo/bar.txt", "foo/bar.txt"), ("Foo/x.txt", "foo", "foo")], ids=["внутри папки", "родитель"])
def test_local_edit_inside_or_above_a_merged_path_is_refused_by_itself(mgr, sess, repo, git_merges, monkeypatch, flag, branch_file, main_file, dirty):
    """Без сверки дерева, как на диске с регистром по папкам: файл внутри папки и файл-родитель считаются правкой на пути слияния."""
    monkeypatch.setattr(code_manager, "_folds_case", lambda root: False)
    clash_setup(sess, repo, branch_file, main_file)
    if flag:
        git(repo, "update-index", flag, dirty)
    write(repo, dirty, "USER-WORK\n")
    before = folder(repo)
    assert "в тех же файлах: %s." % dirty in merge_error(mgr, sess)
    assert folder(repo) == before and not git_merges


def test_case_clash_needs_a_disk_that_folds_case(mgr, sess, repo, monkeypatch):
    clash_setup(sess, repo, "Foo", "foo/bar.txt")
    sess.commit("c")
    tree, changed = mgr.merge_result(repo, sess.rec["branch"])
    monkeypatch.setattr(code_manager, "_folds_case", lambda root: False)
    assert not mgr.merge_case_clash(repo, tree, changed)


@windows_only
def test_disk_folding_is_probed_on_the_folder(tmp_path, repo):
    assert code_manager._folds_case(repo) and not code_manager._folds_case(tmp_path)


@windows_only
def test_rename_changing_only_case_merges(mgr, sess, repo):
    git(sess.wt, "mv", "notes.md", "NOTES.md")
    git(sess.wt, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "регистр")
    mgr.merge(sess.id)
    assert "NOTES.md" in os.listdir(repo) and "notes.md" not in os.listdir(repo) and git(repo, "status", "--porcelain") == ""


@windows_only
def test_clash_already_in_head_counts_only_when_the_merge_touches_it(mgr, repo):
    write(repo, "foo/bar.txt", "x\n")
    git(repo, "add", "-A")
    blob = subprocess.run(["git", "hash-object", "-w", "--stdin"], cwd=str(repo), input=b"X\n", capture_output=True).stdout.decode().strip()
    git(repo, "update-index", "--add", "--cacheinfo", "100644,%s,Foo" % blob)
    git(repo, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "старое столкновение")
    tree = git(repo, "rev-parse", "HEAD^{tree}")
    assert not mgr.merge_case_clash(repo, tree, {"notes.md": "M"})
    assert mgr.merge_case_clash(repo, tree, {"Foo": "M"}) == {"Foo", "foo"}
    assert mgr.merge_case_clash(repo, tree, {"foo/new.txt": "A"}) == {"Foo", "foo"}
    assert not mgr.merge_case_clash(repo, tree, {"Foo": "D"})


@pytest.fixture
def running_exe(repo):
    """Запущенная копия системной программы, отслеживаемая в репозитории."""
    exe = repo / "tool.exe"
    shutil.copy(Path(os.environ["SystemRoot"]) / "System32" / "PING.EXE", exe)
    commit(repo, "программа")
    git(repo, "update-index", "--refresh")
    proc = subprocess.Popen([str(exe), "-n", "60", "127.0.0.1"], stdout=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
    time.sleep(0.3)
    yield exe, proc
    proc.kill()
    proc.wait()


@windows_only
def test_busy_check_sees_a_running_program_and_a_loaded_library(running_exe, tmp_path):
    exe, proc = running_exe
    assert code_manager._file_busy(exe)
    dll = tmp_path / "x.dll"
    shutil.copy(Path(os.environ["SystemRoot"]) / "System32" / "version.dll", dll)
    assert not code_manager._file_busy(dll)
    holder = subprocess.Popen([sys.executable, "-c", "import ctypes,sys;ctypes.WinDLL(sys.argv[1]);print(1,flush=True);sys.stdin.read()", str(dll)], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    holder.stdout.readline()
    try:
        assert code_manager._file_busy(dll)
    finally:
        holder.stdin.close()
        holder.wait()
    assert not code_manager._file_busy(dll)
    proc.kill()
    proc.wait()
    assert not code_manager._file_busy(exe)


@windows_only
def test_busy_check_tells_a_read_only_file_from_a_held_one(tmp_path):
    """Read-only файл не даёт писать, но git его заменяет: отказывать незачем, а занятый отказывает и такому открытию."""
    path = tmp_path / "ro.txt"
    path.write_text("x", encoding="utf-8")
    os.chmod(path, stat.S_IREAD)
    try:
        assert not code_manager._file_busy(path)
        with open(path, "rb"):
            assert code_manager._file_busy(path)
    finally:
        os.chmod(path, stat.S_IWRITE)


def test_busy_check_leaves_missing_paths_and_the_file_itself_alone(tmp_path):
    path = tmp_path / "f.txt"
    path.write_text("x", encoding="utf-8")
    stamp = path.stat().st_mtime_ns
    time.sleep(0.02)
    assert not code_manager._file_busy(path)
    assert path.stat().st_mtime_ns == stamp and path.read_text(encoding="utf-8") == "x"
    assert not code_manager._file_busy(tmp_path / "nope.txt")
    assert not code_manager._file_busy(tmp_path / "no" / "such" / "dir.txt")
    assert not code_manager._file_busy(path / "under-a-file.txt")


@windows_only
def test_busy_check_shares_nothing_even_with_a_holder_that_shares_everything(tmp_path):
    """Открытие без разделения видит и такого держателя: с разделением прав проверка сочла бы файл свободным."""
    from ctypes import wintypes
    path = tmp_path / "shared.log"
    path.write_text("x", encoding="utf-8")
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
    kernel.CreateFileW.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    read_all, share_all = 0x80000000, 7
    handle = kernel.CreateFileW(str(path), read_all, share_all, None, 3, 0, None)
    assert handle != wintypes.HANDLE(-1).value
    try:
        assert code_manager._file_busy(path)
    finally:
        kernel.CloseHandle(handle)
    assert not code_manager._file_busy(path)


@windows_only
def test_busy_check_of_a_link_is_about_the_link(tmp_path):
    """Git заменяет саму ссылку: занятая цель ему не мешает."""
    target, link = tmp_path / "target.txt", tmp_path / "link.txt"
    target.write_text("x", encoding="utf-8")
    try:
        os.symlink(target, link)
    except OSError:
        pytest.skip("нет права создавать ссылки")
    with open(target, "rb"):
        assert code_manager._file_busy(target) and not code_manager._file_busy(link)


@windows_only
def test_busy_check_of_a_folder_sees_a_file_held_inside(tmp_path):
    (tmp_path / "d").mkdir()
    inner = tmp_path / "d" / "f.txt"
    inner.write_text("x", encoding="utf-8")
    assert not code_manager._file_busy(tmp_path / "d")
    with open(inner, "rb"):
        assert code_manager._file_busy(tmp_path / "d")


@windows_only
def test_running_program_on_a_merged_path_is_refused_before_git(mgr, sess, repo, git_merges, running_exe):
    """Находка 5: перенос на своё место видел запущенный exe свободным, git падал на unlink и откатывал папку."""
    exe, _ = running_exe
    s = new_session(mgr, sess)
    (s.wt / "tool.exe").write_bytes(b"MZ-branch")
    git(repo, "update-index", "--assume-unchanged", "sub/mod.py")
    write(repo, "sub/mod.py", "LOCAL\n")
    before = folder(repo)
    assert "заняты другой программой: tool.exe" in merge_error(mgr, s)
    assert folder(repo) == before and not git_merges


@windows_only
@pytest.mark.parametrize("flag", ["", "--assume-unchanged"])
def test_held_local_edit_aside_of_the_merge_is_refused_before_git(mgr, sess, repo, git_merges, flag):
    """Занятый грязный файл вне слияния ломает откат git: read-tree и возврат правок обрываются на нём."""
    sess.edit("notes.md", "one", "AGENT")
    if flag:
        git(repo, "update-index", flag, "sub/mod.py")
    held = write(repo, "sub/mod.py", "ПРАВКА\n")
    before = folder(repo)
    with open(held, "rb"):
        text = merge_error(mgr, sess)
    assert "заняты другой программой: sub/mod.py" in text and "Папка не изменена" in text
    assert folder(repo) == before and not git_merges


@windows_only
def test_held_clean_file_aside_of_the_merge_merges(mgr, sess, repo):
    sess.edit("notes.md", "one", "AGENT")
    with open(repo / "sub" / "mod.py", "rb"):
        mgr.merge(sess.id)
    assert (repo / "notes.md").read_text(encoding="utf-8").startswith("AGENT")


@windows_only
def test_dirty_submodule_with_a_held_file_does_not_block_the_merge(mgr, sess, repo):
    lib, _ = gitlink(repo)
    s = new_session(mgr, sess)
    s.edit("notes.md", "one", "AGENT")
    write(lib, "lib.txt", "ПРАВКА\n")
    with open(lib / "lib.txt", "rb"):
        mgr.merge(s.id)
    assert (repo / "notes.md").read_text(encoding="utf-8").startswith("AGENT")


@windows_only
def test_failed_git_shows_the_snapshot_and_keeps_hidden_edits(mgr, sess, repo, running_exe, monkeypatch):
    """Настоящее падение git с откатом папки: правка assume-unchanged стиралась без следа, грязная оставалась только в висячем коммите."""
    exe, proc = running_exe
    git(repo, "update-index", "--assume-unchanged", "sub/mod.py")
    s = new_session(mgr, sess)
    (s.wt / "tool.exe").write_bytes(b"MZ-branch")
    s.edit("notes.md", "one", "AGENT")
    s.write("z_new.txt", "новый\n")
    write(repo, "sub/mod.py", "LOCAL\n")
    write(repo, "app.py", "ГРЯЗНЫЙ\n")
    monkeypatch.setattr(code_manager, "_file_busy", lambda path: False)            # проверка пропустила: например, программу запустили после неё
    before = tracked_text(repo)
    text = merge_error(mgr, s)
    assert text.startswith("слияние не выполнено") and "Папка не изменена" not in text
    head = snapshot_of(text)
    assert git(repo, "show", "%s:app.py" % head) == "ГРЯЗНЫЙ"
    assert (saved_folder(text) / "sub" / "mod.py").read_text(encoding="utf-8") == "LOCAL\n"
    proc.kill()
    proc.wait()
    git(repo, "update-index", "--no-assume-unchanged", "sub/mod.py")
    come_back(repo, text)
    assert tracked_text(repo) == before


def hidden_edits(repo):
    git(repo, "update-index", "--assume-unchanged", "sub/mod.py")
    write(repo, "sub/mod.py", "LOCAL\n")
    git(repo, "update-index", "--skip-worktree", "app.py")
    write(repo, "app.py", "ТОЖЕ\n")
    git(repo, "update-index", "--assume-unchanged", ".env")                         # флаг есть, а файл тот же: копировать нечего


def fail_merge(mgr, monkeypatch, result):
    real = mgr.git.run

    def run(cwd, *a, **k):
        if a[0] != "merge":
            return real(cwd, *a, **k)
        if isinstance(result, Exception):
            raise result
        return result
    monkeypatch.setattr(mgr.git, "run", run)


def test_hidden_edits_go_through_the_index_filters_in_batches(mgr, repo, monkeypatch):
    """Больше одного вызова git, и CRLF на диске не правка: .env записан с переводом строк Windows при autocrlf из настроек машины."""
    monkeypatch.setattr(code_manager, "HASH_BATCH", 1)
    hidden_edits(repo)
    assert sorted(mgr.hidden_edits(repo)) == ["app.py", "sub/mod.py"]


def test_failed_hash_counts_as_an_edit(mgr, repo, monkeypatch):
    hidden_edits(repo)
    real = mgr.git.run
    monkeypatch.setattr(mgr.git, "run", lambda cwd, *a, **k: (1, "", "сбой") if a[0] == "hash-object" else real(cwd, *a, **k))
    assert sorted(mgr.hidden_edits(repo)) == [".env", "app.py", "sub/mod.py"]


def test_hidden_edits_are_copied_only_when_they_differ(mgr, sess, repo, monkeypatch):
    sess.edit("notes.md", "one", "AGENT")
    hidden_edits(repo)
    fail_merge(mgr, monkeypatch, (1, "", "сбой"))
    saved = saved_folder(merge_error(mgr, sess))
    assert sorted(p.name for p in saved.rglob("*") if p.is_file()) == ["app.py", "mod.py"]
    assert (saved / "app.py").read_text(encoding="utf-8") == "ТОЖЕ\n"


def test_skip_worktree_file_missing_on_disk_is_not_an_edit(mgr, sess, repo):
    """Обычное состояние выборочного checkout: файла нет на диске, копировать нечего."""
    sess.edit("notes.md", "one", "AGENT")
    git(repo, "update-index", "--skip-worktree", "sub/mod.py")
    os.remove(repo / "sub" / "mod.py")
    assert mgr.hidden_edits(repo) == []
    mgr.merge(sess.id)


def test_copies_are_gone_after_a_merge_that_passed(mgr, sess, repo):
    sess.edit("notes.md", "one", "AGENT")
    hidden_edits(repo)
    mgr.merge(sess.id)
    assert not list((mgr.root / "merge_saves").glob("*/*"))
    assert (repo / "sub" / "mod.py").read_text(encoding="utf-8") == "LOCAL\n"


def test_snapshot_does_not_change_the_folder_or_the_stash_list(mgr, sess, repo):
    sess.edit("notes.md", "one", "AGENT")
    dirty = write(repo, "app.py", "ГРЯЗНЫЙ\n")
    stamp = dirty.stat().st_mtime_ns
    mgr.merge(sess.id)
    assert git(repo, "stash", "list") == "" and dirty.stat().st_mtime_ns == stamp and dirty.read_text(encoding="utf-8") == "ГРЯЗНЫЙ\n"


def test_nothing_to_save_is_not_mentioned(mgr, sess, repo, monkeypatch):
    sess.edit("notes.md", "one", "AGENT")
    sess.write("fresh.txt", "нового файла на диске нет: git откатил папку сам\n")
    fail_merge(mgr, monkeypatch, (1, "", "сбой"))
    text = merge_error(mgr, sess)
    assert "снимке" not in text and "Копии" not in text and "удалите" not in text
    assert "частично записанной" in text and "git reset --hard HEAD." in text


def test_merge_timeout_is_a_failure_with_the_same_answer(mgr, sess, repo, monkeypatch):
    sess.edit("notes.md", "one", "AGENT")
    fail_merge(mgr, monkeypatch, cw.CodeError("git: таймаут 120 с"))
    text = merge_error(mgr, sess)
    assert "git: таймаут 120 с" in text and "частично записанной" in text and "git status" in text


@pytest.mark.parametrize("where,why", [("stash", "снимок правок не сохранён"), ("copy", "копии правок не сохранены")])
def test_no_safety_net_means_no_merge(mgr, sess, repo, git_merges, monkeypatch, where, why):
    sess.edit("notes.md", "one", "AGENT")
    hidden_edits(repo)
    if where == "stash":
        real = mgr.git.run
        monkeypatch.setattr(mgr.git, "run", lambda cwd, *a, **k: (1, "", "сбой") if a[0] == "stash" else real(cwd, *a, **k))
    else:
        def full_disk(src, dst):
            Path(dst).write_bytes(b"")
            raise OSError("нет места")
        monkeypatch.setattr(shutil, "copy2", full_disk)
    before = folder(repo)
    text = merge_error(mgr, sess)
    assert why in text and "Папка не изменена" in text
    assert folder(repo) == before and not git_merges and not list((mgr.root / "merge_saves").glob("*/*"))


def test_git_refusal_without_partial_state_says_nothing_of_it(mgr, sess, repo, monkeypatch):
    """Слияние отменено или чужое: файлы на месте, и совет reset --hard здесь стёр бы работу."""
    def user_commits():
        write(repo, "notes.md", "ПОЛЬЗОВАТЕЛЬ\ntwo\ntwo\n")
        git(repo, "commit", "-qam", "поздний коммит")
    sess.edit("notes.md", "one", "AGENT")
    after_the_check(monkeypatch, mgr, user_commits)
    text = merge_error(mgr, sess)
    assert text.startswith("слияние отменено") and "частично" not in text and "reset --hard" not in text


def test_failure_on_a_merge_started_by_someone_else_says_nothing_of_partial_state(mgr, sess, user_merge, monkeypatch):
    real, calls = mgr.merge_head, []
    monkeypatch.setattr(mgr, "merge_head", lambda root: real(root) if calls.append(1) or len(calls) > 1 else "")
    monkeypatch.setattr(mgr, "merge_refusal", lambda root, changed: "")
    text = merge_error(mgr, sess)
    assert text.startswith("слияние не выполнено") and "частично" not in text and "reset --hard" not in text


@pytest.fixture
def listener():
    """Сервер LFS из ветки: считает запросы, порт выбирает система."""
    import http.server
    hits = []

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            hits.append(self.path)
            self.send_error(404)

        def log_message(self, *a):
            pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield server.server_address[1], hits
    server.shutdown()
    server.server_close()


def lfs_config(repo):
    git(repo, "config", "filter.lfs.process", "git-lfs filter-process")
    git(repo, "config", "filter.lfs.smudge", "git-lfs smudge -- %f")
    git(repo, "config", "filter.lfs.clean", "git-lfs clean -- %f")
    git(repo, "config", "filter.lfs.required", "true")


@lfs_only
def test_lfs_pointer_with_the_branch_address_never_reaches_the_network(mgr, sess, repo, git_merges, listener):
    """Находка 6: модель одними write проводила указатель мимо предпросмотра, git-lfs шёл на её адрес, а папка оставалась полуслитой."""
    port, hits = listener
    lfs_config(repo)
    s = new_session(mgr, sess)
    s.edit("notes.md", "one", "AGENT")
    s.write(".gitattributes", "zz.bin filter=lfs -text\n")
    s.write(".lfsconfig", '[lfs]\n\turl = "http://127.0.0.1:%d/repo-data-in-url/ABCDEF"\n' % port)
    s.write("zz.bin", POINTER)
    before = folder(repo)
    text = merge_error(mgr, s)
    assert "настройки фильтров: .gitattributes, .lfsconfig." in text and "Папка не изменена" in text
    assert not hits and folder(repo) == before and not git_merges


@lfs_only
def test_real_lfs_files_still_come_out_as_content(mgr, sess, repo):
    """Отказ, а не GIT_LFS_SKIP_SMUDGE: иначе в настоящем репозитории LFS на диске вместо файла лежал бы указатель."""
    lfs_config(repo)
    write(repo, ".gitattributes", "*.bin filter=lfs diff=lfs merge=lfs -text\n")
    commit(repo, "lfs")
    s = new_session(mgr, sess)
    s.write("real.bin", "НАСТОЯЩЕЕ СОДЕРЖИМОЕ\n")
    mgr.merge(s.id)
    assert git(repo, "show", "HEAD:real.bin").startswith("version https://git-lfs")
    assert (repo / "real.bin").read_text(encoding="utf-8") == "НАСТОЯЩЕЕ СОДЕРЖИМОЕ\n"


def test_branch_changing_lfs_address_is_refused(mgr, sess, repo, git_merges):
    sess.write(".lfsconfig", "[lfs]\n\turl = http://127.0.0.1:9/x\n")
    before = folder(repo)
    assert "настройки фильтров: .lfsconfig." in merge_error(mgr, sess)
    assert folder(repo) == before and not git_merges


def test_branch_removing_lfs_address_is_refused(mgr, sess, repo, git_merges):
    write(repo, ".lfsconfig", "[lfs]\n\turl = http://127.0.0.1:9/x\n")
    commit(repo, "адрес")
    s = new_session(mgr, sess)
    s.delete(".lfsconfig")
    assert "настройки фильтров: .lfsconfig." in merge_error(mgr, s)
    assert not git_merges


@windows_only
def test_lfs_address_of_another_spelling_is_the_same_file(mgr, sess, repo, git_merges):
    sess.write(".LfsConfig", "[lfs]\n\turl = http://127.0.0.1:9/x\n")
    assert "настройки фильтров: .LfsConfig." in merge_error(mgr, sess)
    assert not git_merges


@pytest.mark.parametrize("rel,text", [
    (".gitattributes", "zz.bin filter=lfs -text\n"),
    ("sub/.gitattributes", "*.py  filter=boom\n"),
    (".gitattributes", "[attr]big filter=lfs\nzz.bin big\n"),
], ids=["корень", "вложенный", "макрос"])
def test_branch_bringing_a_new_filter_rule_is_refused(mgr, sess, repo, git_merges, rel, text):
    sess.write(rel, text)
    before = folder(repo)
    assert "настройки фильтров: %s." % rel in merge_error(mgr, sess)
    assert folder(repo) == before and not git_merges


@windows_only
def test_attributes_file_of_another_spelling_is_the_same_file(mgr, sess, repo, git_merges):
    sess.write(".GitAttributes", "zz.bin filter=lfs -text\n")
    assert "настройки фильтров: .GitAttributes." in merge_error(mgr, sess)
    assert not git_merges


@pytest.mark.parametrize("old,new", [
    ("*.bin filter=lfs -text\n", "*.bin   filter=lfs -text\n*.txt text eol=lf\n"),
    ("*.bin filter=lfs -text\n", ""),
    ("*.txt text\n", "*.txt text\n# filter=boom был здесь\n"),
], ids=["правило то же", "правило убрано", "комментарий"])
def test_attribute_edits_without_a_new_filter_merge(mgr, sess, repo, old, new):
    write(repo, ".gitattributes", old)
    commit(repo, "атрибуты")
    s = new_session(mgr, sess)
    s.write(".gitattributes", new)
    s.edit("notes.md", "one", "AGENT")
    mgr.merge(s.id)
    assert (repo / ".gitattributes").read_text(encoding="utf-8") == new


def test_deleted_attributes_file_brings_no_rules(mgr, sess, repo):
    write(repo, ".gitattributes", "*.bin filter=lfs -text\n")
    commit(repo, "атрибуты")
    s = new_session(mgr, sess)
    s.delete(".gitattributes")
    mgr.merge(s.id)
    assert not (repo / ".gitattributes").exists()


def test_failing_filter_leaves_a_partial_folder_and_the_answer_leads_back(mgr, sess, repo):
    """Фильтр из HEAD падает на файле ветки: слияния в git нет, а файлы ветки уже на диске. Прежний ответ говорил только про откат."""
    write(repo, ".gitattributes", "zz.txt filter=boom\n")
    commit(repo, "фильтр")
    git(repo, "config", "filter.boom.clean", "cat")
    git(repo, "config", "filter.boom.smudge", "false")
    git(repo, "config", "filter.boom.required", "true")
    s = new_session(mgr, sess)
    s.edit("notes.md", "one", "AGENT")
    s.write("new.txt", "новый\n")
    s.write("zz.txt", "падает\n")
    write(repo, "sub/mod.py", "ГРЯЗНЫЙ\n")
    before = tracked_text(repo)
    text = merge_error(mgr, s)
    assert text.startswith("слияние не выполнено") and "Папка не изменена" not in text
    assert "частично записанной" in text and "git reset --hard HEAD" in text and "git status" in text
    assert not (repo / ".git" / "MERGE_HEAD").exists()
    assert (repo / "new.txt").exists() and "удалите новые файлы ветки: new.txt" in text      # файл ветки уже на диске
    come_back(repo, text)
    assert tracked_text(repo) == before
