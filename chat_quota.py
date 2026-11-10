"""Квоты чатов: сколько можно создать и как часто. Про хаб не знает, только stdlib.

Чаты общие: одна роль user растила threads.json и /api/state всем ролям. Предел стоит на входе запроса и только отказывает:
записи, которые уже есть, он не трогает и не удаляет. Настройки — раздел settings.chat_limits, значения по умолчанию в DEFAULTS.
"""
import collections
import threading
import time

MIB = 1024 * 1024

# Значение 0 снимает предел, кроме list_size. Обычная работа до них не доходит: 64 МиБ в чате — около 16 миллионов символов кириллицы, тысячи страниц.
DEFAULTS = {
    "chats_per_owner": 2000,            # чатов на владельца
    "chats_total": 20000,               # чатов на хабе
    "chat_mb": 64,                      # объём сообщений одного чата
    "owner_mb": 512,                    # объём сообщений одного автора по всем чатам
    "total_mb": 4096,                   # объём на хабе: id владельца выбирает клиент, смена id не должна снимать предел
    "chats_per_min": 120,               # новых чатов в минуту с одного адреса
    "messages_per_min": 600,            # сообщений в минуту с одного адреса
    "list_size": 1000,                  # свежих сводок в /api/state и /api/threads
}


def read_limits(section):
    """Настройки с подстановкой значений по умолчанию: config.json правят и руками, чужое значение не должно снимать предел или ронять запрос."""
    section = section if isinstance(section, dict) else {}
    out = {}
    for key, fallback in DEFAULTS.items():
        value = section.get(key)
        out[key] = value if type(value) is int and value >= 0 else fallback
    out["list_size"] = out["list_size"] or DEFAULTS["list_size"]
    return out


def validate(section):
    """Проверка раздела при сохранении. ValueError — неизвестное поле или не целое число."""
    if not isinstance(section, dict):
        raise ValueError("chat_limits: объект")
    for key, value in section.items():
        if key not in DEFAULTS:
            raise ValueError("chat_limits: неизвестное поле " + str(key)[:40])
        floor = 1 if key == "list_size" else 0
        if type(value) is not int or not floor <= value <= 10 ** 9:
            raise ValueError("chat_limits.%s: целое число от %d" % (key, floor))


def text_size(text):
    """Размер строки в байтах за постоянное время, с запасом: символ вне ASCII считается как 4 байта, это худший случай на диске и в памяти."""
    return len(text) if text.isascii() else 4 * len(text)


def size_of(value):
    """Примерный объём значения на диске. Без рекурсии: запись могла прийти из старого файла с любой вложенностью."""
    total, stack = 0, [value]
    while stack:
        item = stack.pop()
        total += 8                      # разметка JSON вокруг значения
        if isinstance(item, str):
            total += text_size(item)
        elif isinstance(item, dict):
            stack.extend(item)
            stack.extend(item.values())
        elif isinstance(item, (list, tuple)):
            stack.extend(item)
    return total


class Ledger:
    """Сколько занято. Пересчитывать чаты на каждый запрос нельзя, поэтому счётчики идут вместе с записями. Меняется и читается под threads.lock."""

    def __init__(self):
        self.chats = {}                 # чат -> {кто платит: байт}
        self.owner_of = {}              # чат -> владелец
        self.owned = collections.Counter()      # владелец -> чатов
        self.spent = collections.Counter()      # кто платит -> байт
        self.total = 0

    def track(self, tid, owner):
        """Чат и его владелец. Повторный вызов с новым владельцем переносит чат."""
        if tid in self.owner_of:
            if self.owner_of[tid] == owner:
                return
            self.owned[self.owner_of[tid]] -= 1
        self.owner_of[tid] = owner
        self.owned[owner] += 1

    def charge(self, tid, payer, delta):
        row = self.chats.setdefault(tid, {})
        row[payer] = row.get(payer, 0) + delta
        self.spent[payer] += delta
        self.total += delta

    def empty(self, tid):
        """Снять весь объём чата, чат остаётся."""
        for payer, size in self.chats.pop(tid, {}).items():
            self.spent[payer] -= size
            self.total -= size

    def forget(self, tid):
        self.empty(tid)
        if tid in self.owner_of:
            self.owned[self.owner_of.pop(tid)] -= 1

    def chat(self, tid):
        return sum(self.chats.get(tid, {}).values())


class Rate:
    """Скользящее окно в минуту. Ключ — адрес запроса: id владельца задаёт клиент, а адрес выдаёт сеть."""
    WINDOW = 60.0
    MAX_KEYS = 4096

    def __init__(self, clock=time.monotonic):
        self.clock = clock
        self.lock = threading.Lock()
        self.hits = {}

    def wait(self, key, per_min):
        """-> 0, если запрос принят и учтён, иначе секунды до следующей попытки."""
        if per_min <= 0:
            return 0
        now = self.clock()
        with self.lock:
            hits = self.hits.get(key)
            if hits is None:
                if len(self.hits) >= self.MAX_KEYS:
                    self.hits = {k: v for k, v in self.hits.items() if v and v[-1] > now - self.WINDOW}
                hits = self.hits[key] = collections.deque()
            while hits and hits[0] <= now - self.WINDOW:
                hits.popleft()
            if len(hits) >= per_min:
                return max(1, int(hits[0] + self.WINDOW - now) + 1)
            hits.append(now)
            return 0


def _refusal(code, quota, text):
    return code, {"error": text, "quota": quota}


def _mb(size):
    return max(1, round(size / MIB))


def refuse_chat(limits, ledger, owner, chats_now, size=0):
    """Отказ в новом чате: (код, тело) или None."""
    if limits["chats_total"] and chats_now >= limits["chats_total"]:
        return _refusal(429, "chats_total", "На хабе достигнут общий предел чатов: %d. Удалите ненужные чаты или попросите супер-админа поднять chat_limits.chats_total." % limits["chats_total"])
    if limits["chats_per_owner"] and ledger.owned[owner] >= limits["chats_per_owner"]:
        return _refusal(429, "chats_per_owner", "У вас уже %d чатов, это предел. Удалите ненужные чаты или попросите супер-админа поднять chat_limits.chats_per_owner." % ledger.owned[owner])
    return refuse_volume(limits, ledger, None, owner, size)


def refuse_volume(limits, ledger, tid, payer, size):
    """Отказ, если новые данные не помещаются: (код, тело) или None. tid — None для нового чата."""
    if limits["chat_mb"] and tid is not None and ledger.chat(tid) + size > limits["chat_mb"] * MIB:
        return _refusal(413, "chat_mb", "Чат заполнен: предел %d МБ на чат. Начните новый чат, сообщения этого чата остаются на месте." % limits["chat_mb"])
    if limits["owner_mb"] and ledger.spent[payer] + size > limits["owner_mb"] * MIB:
        return _refusal(413, "owner_mb", "Ваши сообщения заняли %d МБ при пределе %d МБ. Удалите ненужные чаты или попросите супер-админа поднять chat_limits.owner_mb." % (_mb(ledger.spent[payer]), limits["owner_mb"]))
    if limits["total_mb"] and ledger.total + size > limits["total_mb"] * MIB:
        return _refusal(413, "total_mb", "На хабе достигнут общий предел объёма сообщений: %d МБ. Удалите ненужные чаты или попросите супер-админа поднять chat_limits.total_mb." % limits["total_mb"])
    return None


def refuse_rate(rate, key, per_min, what):
    """Отказ по частоте: (429, тело) или None. what — родительный падеж: «новых чатов»."""
    wait = rate.wait(key, per_min)
    if not wait:
        return None
    code, body = _refusal(429, "rate", "Слишком часто: не больше %d %s в минуту. Повторите через %d с." % (per_min, what, wait))
    return code, dict(body, retry_after=wait)
