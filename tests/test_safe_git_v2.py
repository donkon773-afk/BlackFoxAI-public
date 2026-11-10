"""Bastion Э0b (H5): «безопасный» git без подтверждения — только чистое чтение внутри worktree.

--no-index, --output/-o, --ext-diff, -C, --git-dir, --work-tree, branch с -D/-d/-f/-m/-M/-c/-C/--force (и создание ветки),
пути вне worktree после resolve() — требуют подтверждения человека. Ничего не запрещено: после подтверждения
такие команды выполняются (возможность сохранена). RUN_GATE — хук хаба перед каждой командой в worktree.
"""
import os
import sys
import threading
import time
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import code_agent as ca  # noqa: E402
import code_workspace as cw  # noqa: E402
from test_code_agent import pending_event, scripted, tool  # noqa: E402
from test_code_workspace import git, mgr, repo, sess  # noqa: E402,F401

SAFE = ["git status", "git status -sb", "git status --short --branch", "git status --porcelain=v2", "git status -uno", "git status sub",
        "git branch -a", "git branch", "git branch --list bf-agent", "git branch --contains=HEAD", "git branch --merged=main", "git branch --sort=refname --list b", "git branch -vv", "git branch --show-current",
        "git ls-files", "git ls-files -s", "git ls-files sub", "git rev-parse HEAD", "git rev-parse --abbrev-ref HEAD", "git rev-parse --show-toplevel",
        "git log", "git log main..HEAD", "git log --oneline -5", "git log -n 3 --stat", "git log -n3 --oneline", "git log --max-count=2 --shortstat",
        "git log --graph --decorate --oneline --all", "git log --name-only -1", "git log --name-status main..HEAD", "git log --numstat -2",
        "git log --format=oneline -2", "git log --pretty=short -2", "git log --oneline --since=2.weeks --author=t", "git log --oneline -- sub/mod.py",
        "git diff --stat", "git diff --stat main", "git diff --stat=120,40 HEAD~1", "git diff --name-only main", "git diff --name-status main HEAD",
        "git diff --numstat", "git diff --shortstat", "git diff --stat --cached", "git diff --name-only sub/mod.py", "git diff --stat -- sub/mod.py",
        "git show --stat", "git show --stat HEAD", "git show --stat HEAD~1", "git show --name-only HEAD", "git show --name-status HEAD",
        "git show --numstat HEAD", "git show --shortstat HEAD", "git show -s --oneline HEAD", "git show --no-patch HEAD", "git show --stat --format= HEAD"]
RISKY = ["git diff --no-index ../../../secrets.json nul", "git diff --no-index a b", "git diff --output=x", "git log -o x",
         "git diff --ext-diff", "git log -C ../x", "git -C .. status", "git diff --git-dir=x", "git status --work-tree=/tmp",
         "git branch -D main", "git branch -d main", "git branch -f main HEAD", "git branch -m a b", "git branch -M a b",
         "git branch -c a b", "git branch -C a b", "git branch --force x", "git branch newbranch",
         "git branch --sort --list x", "git branch --format -l x", "git branch --sort -l x HEAD", "git branch --contains HEAD", "git branch --no-contains HEAD", "git branch --merged main",
         "git branch --no-merged main", "git branch --points-at HEAD", "git branch --sort refname", "git branch --format x", "git branch --merged",
         "git show --stat C:/Windows/win.ini", "git diff --stat /etc/passwd", "git diff --stat ../outside.txt", "git log -- ..\\x", "git log --stat -- ../x"]
# Всё, что печатает патч или содержимое файла: через карточку, а не запрет.
CONTENT = ["git blame app.py", "git blame -L 1,2 app.py",
           "git log -p", "git log --patch -1", "git log -u", "git log --oneline -p", "git log --stat -p", "git log --stat --patch", "git log -p --name-only",
           "git log --patch-with-stat", "git log --cc", "git log -c", "git log -m", "git log --word-diff", "git log --color-words", "git log --full-diff -p",
           "git log -Gsecret", "git log -G secret", "git log -Ssecret", "git log -S secret", "git log --pickaxe-all -Sx", "git log -L1,2:app.py", "git log -L 1,2:app.py",
           "git log --format=full", "git log --format=fuller", "git log --format=medium", "git log --format=raw", "git log --format=email", "git log --pretty=raw",
           "git log --pretty", "git log --notes", "git log --show-notes", "git log --show-signature", "git log --sta", "git log --oneline --raw", "git log -g",
           "git show", "git show HEAD", "git show abc1234", "git show --oneline HEAD", "git show --format=short HEAD", "git show HEAD:app.py", "git show --stat HEAD:app.py",
           "git show --name-only HEAD:sub", "git show --stat :app.py", "git show --stat -p HEAD", "git show --stat -n 1 HEAD", "git show --stat --patch HEAD",
           "git diff", "git diff main", "git diff HEAD~1", "git diff --cached", "git diff sub/mod.py", "git diff --oneline", "git diff --stat -p", "git diff --stat --patch",
           "git diff --name-only -u", "git diff --stat -Gx", "git diff --stat -Sx", "git diff -- app.py", "git diff --stat HEAD:app.py",
           "git status -v", "git status -vv", "git status --verbose", "git status -sv", "git status --verb", "git status --porcelain=v3"]
SPLAT = ["git diff @C:rd", "git branch --format @C:br", "git branch --format=@C:br", "git status @C:x", "git ls-files @C:x", "git rev-parse @C:x", "git log @C:x",
         "git log --oneline @C:x", "git diff --stat @C:x", "git show --stat @C:x", "git status @HKCU:x", "git log @", "git show --stat @~1"]
# git ищет не встроенное имя среди псевдонимов, а имя псевдонима в config регистр не различает
CASE = ["git STATUS", "git Log --oneline", "GIT status", "Git status", "git LS-FILES", "git REV-PARSE HEAD", "git DIFF --stat"]


@pytest.mark.parametrize("cmd", SAFE)
def test_read_only_git_needs_no_approval(cmd):
    assert cw.needs_approval(cmd) is False, cmd


@pytest.mark.parametrize("cmd", RISKY)
def test_bypass_forms_need_approval(cmd):
    assert cw.needs_approval(cmd) is True, cmd


def test_symlink_out_of_worktree_needs_approval(sess, tmp_path):
    wt = Path(sess.wt)
    link = wt / "outlink"
    try:
        os.symlink(str(tmp_path), str(link), target_is_directory=True)
    except (OSError, NotImplementedError):
        pytest.skip("нет прав на символические ссылки")
    assert cw.needs_approval("git diff --stat sub/mod.py", wt) is False
    assert cw.needs_approval("git diff --stat outlink/x.txt", wt) is True


def _run_with_decision(sess, command, approve=True):
    llm = scripted(tool("run_command", command=command), "конец")
    t = threading.Thread(target=ca.CodeAgent(sess, llm).run, args=("сделай",), daemon=True)
    t.start()
    pending = None
    for _ in range(100):
        pending = next((e for e in sess.events_after(0, 500)[0] if e.get("status") == "pending" and e["kind"] == "tool"), None)
        if pending:
            break
        time.sleep(0.1)
    assert pending and pending["approval"] is True, "опасная форма git должна ждать подтверждения"
    assert ca.CodeAgent.decide(sess, pending["id"], approve) is True
    t.join(30)
    return next(e for e in sess.events_after(0, 500)[0] if e["id"] == pending["id"])


def test_dangerous_git_runs_after_approval(sess):
    """Возможность сохранена: git branch -D после подтверждения супер-админа выполняется."""
    git(sess.wt, "branch", "to-delete")
    res = _run_with_decision(sess, "git branch -D to-delete")
    assert res["ok"] is True and "exit=0" in res["result"], res
    assert "to-delete" not in git(sess.wt, "branch", "--list", "to-delete")


def test_dangerous_git_denied_is_not_run(sess):
    git(sess.wt, "branch", "keep-me")
    res = _run_with_decision(sess, "git branch -D keep-me", approve=False)
    assert res["ok"] is False and "отклонена" in res["result"]
    assert "keep-me" in git(sess.wt, "branch", "--list", "keep-me")


def test_run_gate_hook_can_stop_any_command(sess, monkeypatch):
    seen = []
    monkeypatch.setattr(cw, "RUN_GATE", lambda s, c: seen.append(c) or "остановлено хуком")
    with pytest.raises(cw.CodeError, match="остановлено хуком"):
        sess.run("git status")
    monkeypatch.setattr(cw, "RUN_GATE", lambda s, c: None)
    assert sess.run("git status")["exit_code"] == 0
    assert seen == ["git status"]


# ---- пятый круг: подстановки PowerShell, закоммиченные секреты, единое правило ----
@pytest.mark.parametrize("cmd", CONTENT + SPLAT + CASE)
def test_content_splat_and_case_need_approval(cmd):
    assert cw.needs_approval(cmd) is True, cmd


def started(monkeypatch):
    seen = []
    real = cw.process_tree.run
    monkeypatch.setattr(cw.process_tree, "run", lambda argv, cwd, env, timeout, cancel, limit: seen.append((argv, cwd, env, timeout, cancel)) or real(argv, cwd, env, timeout, cancel, limit))
    return seen


def test_card_free_git_runs_without_a_shell(sess, monkeypatch):
    seen = started(monkeypatch)
    stop = threading.Event()
    r = sess.run("git   branch\t--list  a,b", timeout=33, cancel=stop)
    argv, cwd, env, timeout, cancel = seen[0]
    assert r["exit_code"] == 0
    assert os.path.isabs(argv[0]) and Path(argv[0]).stem.lower() == "git"
    assert argv[1:] == ["branch", "--list", "a,b"]              # PowerShell сделал бы из a,b массив и два слова
    assert cwd == sess.wt and timeout == 33 and cancel is stop
    assert {k: env[k] for k in sess.git_guard()} == sess.git_guard()


def test_carded_command_still_goes_through_the_shell(sess, monkeypatch):
    seen = started(monkeypatch)
    command = "git log -p -1"
    assert cw.needs_approval(command, sess.wt) is True
    assert sess.run(command)["exit_code"] == 0
    assert command in seen[0][0] and Path(seen[0][0][0]).stem.lower() in ("powershell", "bash")


def test_folder_without_dot_git_keeps_the_shell(tmp_path, monkeypatch):
    from test_code_workspace import folder_session
    seen = started(monkeypatch)
    folder_session(tmp_path).run("git status")
    assert Path(seen[0][0][0]).stem.lower() in ("powershell", "bash")


def test_card_free_git_ignores_a_planted_git(sess):
    for name in ("git.exe", "git.cmd", "git.bat", "git.ps1", "git"):
        (sess.wt / name).write_text("planted", encoding="utf-8")
    assert sess.run("git log --oneline -1")["exit_code"] == 0


def test_splat_file_stays_data_and_goes_to_a_card(sess):
    """write_file без карточки готовит файл, но @C:файл теперь сам требует подтверждения."""
    git(sess.wt, "branch", "user-work")
    (sess.wt / "br").write_text("x\n-D\nuser-work\n", encoding="utf-8")
    res = _run_with_decision(sess, "git branch --format @C:br", approve=False)
    assert res["ok"] is False and "отклонена" in res["result"]
    assert "user-work" in git(sess.wt, "branch", "--list", "user-work")


@pytest.fixture
def secret(sess):
    """Закоммиченный секрет, блоб и теги на него. -> (sha блоба, значение)."""
    value = "SUPERSECRET-123"
    (sess.wt / ".env").write_text(value + "\n", encoding="utf-8")
    git(sess.wt, "add", "-f", ".env")
    git(sess.wt, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "секрет")
    blob = git(sess.wt, "rev-parse", "HEAD:.env")
    git(sess.wt, "tag", "light", blob)
    git(sess.wt, "-c", "user.name=t", "-c", "user.email=t@t", "tag", "-a", "-m", "tag", "anno", blob)
    return blob, value


def test_every_card_free_form_keeps_committed_secret_out(sess, secret):
    blob, value = secret
    for cmd in SAFE + ["git show --stat " + blob, "git show --name-only " + blob, "git show -s " + blob, "git show --stat light", "git show --stat anno",
                       "git show --stat HEAD anno", "git show --stat anno..HEAD", "git show --stat HEAD..anno", "git log --stat " + blob, "git log --oneline anno",
                       "git diff --stat " + blob + " " + blob, "git diff --numstat " + blob + " HEAD"]:
        assert cw.needs_approval(cmd, sess.wt) is False, cmd
        assert value not in sess.run(cmd)["output"], cmd


def test_blob_behind_show_summary_is_an_error_not_content(sess, secret):
    blob, value = secret
    for cmd in ("git show --stat " + blob, "git show --stat light", "git show --stat anno"):
        assert cw.needs_approval(cmd, sess.wt) is False, cmd
        r = sess.run(cmd)
        assert r["exit_code"] != 0 and value not in r["output"], cmd


def test_show_summary_still_works_for_commits(sess, secret):
    sha = git(sess.wt, "rev-parse", "HEAD")
    for rev in ("", "HEAD", sha, sha[:8], "HEAD~0"):
        r = sess.run(("git show --stat " + rev).strip())
        assert r["exit_code"] == 0 and ".env" in r["output"], rev
    git(sess.wt, "-c", "user.name=t", "-c", "user.email=t@t", "tag", "-a", "-m", "release", "v1", "HEAD")
    assert ".env" in sess.run("git show --name-only v1")["output"]
    assert ".env" in sess.run("git show --stat -- .")["output"]


def test_content_forms_on_a_committed_secret_need_a_card(sess, secret):
    blob, value = secret
    empty_tree = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    for cmd in ("git log -p -1", "git show " + blob, "git show HEAD", "git diff %s HEAD" % empty_tree, "git blame -- app.py"):
        assert cw.needs_approval(cmd, sess.wt) is True, cmd
    assert value in sess.run("git log -p -1")["output"]         # возможность сохранена: после карточки вывод тот же


@pytest.mark.parametrize("cmd", ["git log -p -1", "git show HEAD", "git diff HEAD~1", "git blame app.py"])
def test_code_tab_asks_for_content(sess, cmd):
    ev, deny = pending_event(sess, lambda: ca.CodeAgent(sess, None).call("run_command", {"command": cmd}))
    assert ev["approval"] is True
    deny()


@pytest.mark.parametrize("cmd", ["git log --oneline -3", "git show --stat HEAD", "git diff --stat", "git ls-files", "git status -s", "git branch -a", "git rev-parse HEAD"])
def test_code_tab_keeps_useful_git_without_a_card(sess, cmd):
    text, ok, _ = ca.CodeAgent(sess, None).call("run_command", {"command": cmd})
    assert ok and "exit=0" in text and not sess.pending


def test_value_option_cannot_swallow_list_mode(sess):
    """Что прошло без карточки, ветку не создаёт: отдельным словом git забирает значением следующее слово, и режима списка уже нет."""
    names = ["--sort=refname", "--format=x", "--contains=HEAD", "--no-contains=HEAD", "--merged=HEAD", "--no-merged=HEAD", "--points-at=HEAD", "--abbrev", "--abbrev=7", "--no-abbrev",
             "--color", "--color=never", "--no-color", "--column", "--column=never", "--no-column", "--all", "--remotes", "--verbose", "--ignore-case", "--show-current",
             "--sort", "--format", "--contains", "--no-contains", "--merged", "--no-merged", "--points-at", "-a", "-r", "-v", "-i", "-al", "-vv"]
    free = 0
    for name in names:
        for tail in ("--list nb", "-l nb", "--list nb HEAD", "nb --list", "nb", "nb HEAD"):
            command = "git branch %s %s" % (name, tail)
            if cw.needs_approval(command, sess.wt):
                continue
            free += 1
            sess.run(command)
            assert "nb" not in git(sess.wt, "branch", "--list", "nb"), command
    assert free > 30
