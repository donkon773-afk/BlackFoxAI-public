"""Скачивает страницы docs.typesafe.ai в data/_snapshot/ (локальный кэш для сверки).

Кэш в git не попадает (см. data/.gitignore): текст документации не копируем.
Список страниц — pages.txt рядом (путь без «.md», # — комментарий). Кроме страниц
в кэш кладутся индекс llms.txt и схема API openapi.json.
Запуск: python typesafe/data/fetch_docs.py
"""
import os
import sys
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "_snapshot")
EXTRA = {  # файл в кэше -> адрес
    "_llms.txt": "https://docs.typesafe.ai/llms.txt",
    "_openapi.json": "https://api.typesafe.ai/openapi.json",
}


def pages():
    with open(os.path.join(HERE, "pages.txt"), encoding="utf-8") as f:
        return [s.strip() for s in f if s.strip() and not s.lstrip().startswith("#")]


def get(url):
    req = urllib.request.Request(url, headers={"User-Agent": "atlas-ts1"})
    return urllib.request.urlopen(req, timeout=30).read()


def main():
    if hasattr(sys.stdout, "reconfigure"):  # консоль Windows (cp1252) не печатает кириллицу
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    os.makedirs(OUT, exist_ok=True)
    jobs = [(p.replace("/", "_") + ".md", f"https://docs.typesafe.ai/{p}.md") for p in pages()]
    jobs += list(EXTRA.items())
    fails = 0
    for name, url in jobs:
        try:
            data = get(url)
            with open(os.path.join(OUT, name), "wb") as f:
                f.write(data)
            print(len(data), name)
        except Exception as e:  # noqa: BLE001
            fails += 1
            print("FAIL", name, e)
    print(f"страниц: {len(jobs)}, ошибок: {fails}")


if __name__ == "__main__":
    main()
