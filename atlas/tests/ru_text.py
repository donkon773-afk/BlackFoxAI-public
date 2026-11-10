"""Видимый текст атласа и проверка типичных проблем русского текста.

  python tests/ru_text.py neural            — отчёт о находках по разделам
  python tests/ru_text.py neural --dump F   — весь видимый текст по разделам в файл F (для вычитки редактором)

Ловит только формальные признаки (кальки, канцелярит, кавычки, дефис вместо тире, пробелы перед знаками,
числа без неразрывного пробела перед единицами). Смысл и естественность фраз проверяет человек-редактор:
скрипт лишь показывает, где смотреть в первую очередь. Код, формулы и элементы управления не проверяются.
"""
import html.parser
import re
import sys
from pathlib import Path

ATLAS = Path(__file__).resolve().parent.parent

SKIP_TAGS = {"script", "style", "code", "pre", "kbd", "samp", "svg", "math", "noscript"}
VOID = {"br", "img", "input", "hr", "meta", "link", "source", "wbr", "col", "area", "base", "embed", "param", "track"}

# (название, регулярное выражение, пояснение)
RULES = [
    ("кавычки", r'(?<![=\w])"[А-Яа-яЁё][^"]{0,80}"', "английские кавычки в русском тексте — нужны «ёлочки»"),
    ("дефис-тире", r"\s-\s", "дефис вместо тире — нужно « — »"),
    ("пробел-знак", r"\s+[,.;:!?)](?!\d)", "пробел перед знаком препинания"),
    ("двойной-пробел", r"\S  +\S", "двойной пробел"),
    ("единицы", "", None),
    ("является", r"\bявля(?:ется|ются|лся|лась|лось|лись)\b", "канцелярит: чаще всего лучше «это» или переписать"),
    ("осуществлять", r"\bосуществля\w*|\bпроизвод(?:ится|ятся)\b", "канцелярит"),
    ("данный", r"\bданн(?:ый|ая|ое|ого|ой|ому|ую)\b", "канцелярит «данный» вместо «этот» (слово «данные» в значении data — норма)"),
    ("в рамках", r"\bв рамках\b", "канцелярит"),
    ("это про", r"\b[Ээ]то про\b|\bвсё про\b", "калька «это про…»"),
    ("в терминах", r"\bв терминах\b", "калька «in terms of»"),
    ("делает смысл", r"\bделает смысл|\bимеет смысл\s+(?:что|чтобы)\b", "калька"),
    ("на самом деле", r"\b[Нн]а самом деле\b", "часто лишняя связка-калька «actually»"),
    ("англицизмы", r"\b(?:фич[аиеуой]|имплемент\w*|перформанс\w*|юзкейс\w*|кейс(?:ов|ы|ах)?|дефолт\w*|апдейт\w*|ресёрч\w*|воркфлоу)\b", "англицизм — есть русское слово"),
    ("благодаря-кого", r"\b(?:благодаря|согласно|вопреки)\s+(?:\w+\s+)?(?:него|неё|их|чего|того|этого|которого)\b", "«благодаря/согласно/вопреки» требуют дательного падежа"),
    ("повтор-слова", r"\b([а-яё]{4,})\s+\1\b", "повтор слова подряд"),
    ("цепочка-родительных", r"(?:\b[а-яё]+(?:ости|ения|ания|ации|ки|ии)\s+){3,}", "нанизывание родительных падежей"),
    ("латиница-в-слове", r"\b(?=\w*[а-яё])(?=\w*[a-z])\w+\b", "смесь кириллицы и латиницы в одном слове (опечатка или подмена букв)"),
]
UNIT_NBSP = re.compile(r"\d (?:ГБ|МБ|КБ|ТБ|мс|мкс|Вт|ГБ/с|ток/с)\b")


class Text(html.parser.HTMLParser):
    """Собирает видимый текст по разделам <section id=...>."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.stack, self.skip = [], 0
        self.sections, self.cur = [], None
        self.buf = []

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if tag in VOID:
            if tag == "br":
                self.buf.append("\n")
            return
        self.stack.append(tag)
        if tag in SKIP_TAGS or a.get("aria-hidden") == "true" or "hidden" in a:
            if tag in {"code", "kbd", "samp", "math"} and not self.skip:
                self.buf.append("⟨код⟩")               # чтобы на месте вырезанного кода не оставалась «дыра» перед знаком
            self.skip += 1
            self.stack[-1] = (tag, "skip")
        if tag == "section" and a.get("id"):
            self.flush()
            self.cur = a["id"]
        if tag in {"p", "li", "h1", "h2", "h3", "h4", "div", "td", "th", "dt", "dd", "summary", "figcaption", "button", "label", "option", "aside"}:
            self.buf.append("\n")

    def handle_endtag(self, tag):
        while self.stack:
            t = self.stack.pop()
            if isinstance(t, tuple):
                self.skip -= 1
                t = t[0]
            if t == tag:
                break

    def handle_data(self, d):
        if not self.skip:
            self.buf.append(d)

    def flush(self):
        txt = re.sub(r"[ \t\r\f\v]+", " ", "".join(self.buf))
        lines = [l.strip() for l in txt.split("\n") if l.strip()]
        if lines:
            self.sections.append((self.cur or "(до первого раздела)", lines))
        self.buf = []

    def close(self):
        super().close()
        self.flush()


def sections(aid):
    p = Text()
    p.feed((ATLAS / aid / "index.html").read_text(encoding="utf-8"))
    p.close()
    return p.sections


def lint(aid):
    found = []
    for sid, lines in sections(aid):
        for line in lines:
            for name, rx, why in RULES:
                if name == "единицы":
                    for m in UNIT_NBSP.finditer(line):
                        found.append((sid, name, m.group(0), "обычный пробел перед единицей — нужен неразрывный", line))
                    continue
                for m in re.finditer(rx, line, flags=re.IGNORECASE if name not in {"латиница-в-слове", "кавычки"} else 0):
                    found.append((sid, name, m.group(0), why, line))
    return found


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    aid = sys.argv[1]
    if "--dump" in sys.argv:
        out = Path(sys.argv[sys.argv.index("--dump") + 1])
        with out.open("w", encoding="utf-8") as f:
            for sid, lines in sections(aid):
                f.write(f"\n===== #{sid} =====\n" + "\n".join(lines) + "\n")
        print(f"текст {aid}: {out}")
        return
    found = lint(aid)
    by = {}
    for f in found:
        by[f[1]] = by.get(f[1], 0) + 1
    print(f"{aid}: находок {len(found)} — " + ", ".join(f"{k} {v}" for k, v in sorted(by.items(), key=lambda x: -x[1])))
    for sid, name, hit, why, line in found[: int(sys.argv[2]) if len(sys.argv) > 2 and sys.argv[2].isdigit() else 40]:
        ctx = line if len(line) < 160 else "…" + line[max(0, line.find(hit) - 70): line.find(hit) + 80] + "…"
        print(f"  #{sid} [{name}] «{hit}» — {why}\n      {ctx}")


if __name__ == "__main__":
    main()
