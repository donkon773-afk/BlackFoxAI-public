"""Выкладка собранных атласов во вкладку «Атласы» хаба: atlas/<id>/ → web/atlas/<id>/.

Хаб отдаёт web/ как статику, поэтому во вкладку попадают только файлы, нужные странице
в браузере: локальная сборка index.html (ссылки между атласами относительные), стили
в корне атласа и папки js/, img/, assets/. Исходники, данные сверки, publish-версии и
локальный прокси TypeSafe не копируются. Каталог библиотеки — web/atlas/library.json:
описание из atlas/library.json плюс дата и число разделов собранной страницы.

Запуск: sh build.sh hub   (или python sync_hub.py)
"""
import datetime
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

ATLAS = Path(__file__).resolve().parent
OUT = ATLAS.parent / "web" / "atlas"
DIRS = ("js", "img", "assets")


def last_change(aid):
    """Дата последнего изменения атласа: незакоммиченные правки — сегодня, иначе дата последнего коммита папки."""
    git = lambda *a: subprocess.run(["git", *a, "--", str(ATLAS / aid)], cwd=ATLAS, capture_output=True, text=True).stdout.strip()
    today = datetime.date.today().isoformat()
    try:
        return today if git("status", "--porcelain") else (git("log", "-1", "--format=%cs") or today)
    except OSError:                                      # git не установлен
        return today


def sync(aid):
    src, dst = ATLAS / aid, OUT / aid
    if dst.exists():
        shutil.rmtree(dst)
    dst.mkdir(parents=True)
    shutil.copy2(src / "index.html", dst / "index.html")
    for css in sorted(src.glob("*.css")):
        shutil.copy2(css, dst / css.name)
    for d in DIRS:
        if (src / d).is_dir():
            shutil.copytree(src / d, dst / d, ignore=shutil.ignore_patterns("__pycache__", "*.py", "*.map"))
    html = (src / "index.html").read_text(encoding="utf-8")
    sections = len(re.findall(r"<h2[\s>]", html))
    updated = last_change(aid)
    size = sum(f.stat().st_size for f in dst.rglob("*") if f.is_file())
    return {"sections": sections, "updated": updated, "size": size}


def main():
    sys.stdout.reconfigure(encoding="utf-8")   # консоль Windows по умолчанию не в UTF-8
    lib = json.loads((ATLAS / "library.json").read_text(encoding="utf-8"))
    OUT.mkdir(parents=True, exist_ok=True)
    for a in lib["atlases"]:
        a.update(sync(a["id"]))
        a["path"] = f"atlas/{a['id']}/index.html"
    lib["built"] = datetime.datetime.now().isoformat(timespec="seconds")
    (OUT / "library.json").write_text(json.dumps(lib, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print("хаб: " + ", ".join(f"{a['id']} ({a['sections']} разд., {a['size'] // 1024} КБ)" for a in lib["atlases"]))


if __name__ == "__main__":
    main()
