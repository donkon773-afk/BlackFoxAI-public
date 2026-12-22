# BlackFox AI Workstation

Русский · [English](README_EN.md)

Веб-платформа для кластера локальных языковых моделей. Один хаб объединяет серверы LM Studio, llama.cpp, Ollama, vLLM и другие серверы с OpenAI-совместимым API. Через браузер доступны чаты, модели, узлы, задачи, память и среда разработки.

Обновление включает текущие версии хаба и агента узла, MCP-шлюз и stdio-мост, Студию, агентные системы, управление задачами, загрузчик моделей, веб-интерфейс/PWA и три интерактивных атласа: нейросетей, BlackFox и Jev.

> [!NOTE]
> **🇬🇧 A note from the author**
>
> Hi to anyone who clicked the wrong link and ended up here. I'm a beginner "vibe coder" (lol) from Ukraine, and everything you see here is my new hobby, which I picked up in summer 2026. Fair warning: I build all of this mostly for my own needs. A random idea pops into my head, and I start hammering the keyboard like a maniac at night, while something explodes over the rooftops again.
>
> The big idea: an ecosystem for running and managing LLMs comfortably, using every method available, on a tight budget. Long story short, money's tight. Have you SEEN RAM prices?? :(
>
> I'm not chasing attention or stars, but I'll be glad if any of this turns out useful to someone.

<details>
<summary>🇺🇦 Від автора (українською)</summary>

Привіт тим, хто випадково натиснув не те посилання й опинився тут. Я «вайбкодер»-початківець (лол) з України, і все, що ви тут бачите, це моє нове захоплення, яким я займаюся з літа 2026 року. Одразу попереджаю: усе це я роблю насамперед під власні потреби. Приходить випадкова ідея, і я починаю маніакально гамселити по клавішах уночі, поки над дахом знову щось вибухає.

Головна ідея: екосистема для зручного запуску й керування LLM усіма доступними способами за обмеженого бюджету. Коротше, грошей мало. Ви взагалі бачили ціни на пам'ять?? :(

Я не женуся за увагою та зірочками, але буду радий, якщо мої напрацювання комусь знадобляться.

</details>

<details>
<summary>🇷🇺 От автора (на русском)</summary>

Привет тем, кто случайно нажал не ту ссылку и оказался здесь. Я начинающий «вайб-кодер» (лол) из Украины, и всё, что вы тут видите, это моё новое увлечение, которым я занимаюсь с лета 2026 года. Сразу предупреждаю: всё это я делаю в первую очередь под свои нужды. Приходит случайная идея, и я начинаю маниакально долбить по клавишам ночью, пока над крышей что-то опять взрывается.

Основная идея: экосистема для удобного запуска и управления LLM всеми доступными способами при ограниченном бюджете. Короче, денег мало. Вы вообще видели цены на память?? :(

Я не гонюсь за вниманием и звёздочками, но буду рад, если мои наработки кому-то пригодятся.

</details>

## Скриншоты

Демо-хаб с двумя узлами llama.cpp на одном ПК и небольшой моделью Qwen3-0.6B.

<table>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/chat.png"><img src="docs/screenshots/chat.png" width="420" alt="Чат с локальной моделью"></a><br><sub>Чат с локальной моделью</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/telemetry.png"><img src="docs/screenshots/telemetry.png" width="420" alt="Карта кластера и телеметрия"></a><br><sub>Карта кластера и телеметрия</sub></td>
  </tr>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/models.png"><img src="docs/screenshots/models.png" width="420" alt="Модели на узле и расчёт памяти"></a><br><sub>Модели на узле и расчёт памяти</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/terminal.png"><img src="docs/screenshots/terminal.png" width="420" alt="Терминал и схема сети"></a><br><sub>Терминал и схема сети</sub></td>
  </tr>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/agents.png"><img src="docs/screenshots/agents.png" width="420" alt="Агентные системы"></a><br><sub>Агентные системы</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/atlases.png"><img src="docs/screenshots/atlases.png" width="420" alt="Библиотека атласов"></a><br><sub>Библиотека атласов</sub></td>
  </tr>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/atlas-neural.png"><img src="docs/screenshots/atlas-neural.png" width="420" alt="Атлас нейросети"></a><br><sub>Атлас нейросети</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/atlas-cluster.png"><img src="docs/screenshots/atlas-cluster.png" width="420" alt="Атлас кластера BlackFox"></a><br><sub>Атлас кластера BlackFox</sub></td>
  </tr>
</table>

## Запуск

Нужен Python 3.10 или новее; проверки выпуска выполняются на Python 3.12. Ядро использует стандартную библиотеку Python. Необязательные средства управления рабочим столом и запуска моделей имеют собственные зависимости.

```sh
python hub_server.py 8765
```

На компьютере хаба откройте `http://127.0.0.1:8765/`. Введите одноразовый код настройки из окна запуска и задайте собственный пароль владельца. Затем настройте адреса своих серверов моделей. Примерные адреса localhost не запускают модели автоматически. Готовых паролей, ключей облачных сервисов, токенов MCP и сертификатов в поставке нет.

Переключатель **RU / EN** находится в верхней панели и в окне входа. Выбор сохраняется локально и применяется к атласам. Можно открыть `/?lang=en` или `/?lang=ru`. Перевод входит в поставку и работает без облачного переводчика. Сообщения, ответы моделей, команды и значения полей сохраняют исходный язык.

Английские учебные тексты подготовлены локальным машинным переводом с корректировкой терминологии. Русский оригинал доступен для сверки технических формулировок. Расчёты и интерактивные модули общие для двух языков.

## MCP

По умолчанию шлюз выключен. Включите его в панели управления хабом и выпустите собственный токен BlackFox с нужными правами. Сам MCP не требует API-ключа облачной модели. Справка по stdio-мосту: `python blackfox_mcp_stdio.py --help`. Облачные интеграции необязательны; свои ключи оператор добавляет отдельно.

## Публичная и полная версии

В публичной версии сохранены функции защиты платформы. Закрытые главы о системной безопасности и связанные учебные модули заменены надписями `[Данные Удалены]SCP` и `[DATA EXPUNGED]SCP`. Приватная версия содержит полную документацию и атласы. Обе версии публикуются без рабочих данных, паролей, секретов, сертификатов, чатов, журналов и локальных кэшей.

При запуске хаб создаёт локальную папку `data/`. Храните её и резервные копии приватно. Для других устройств настройте собственную доверенную сеть и HTTPS. Для работы с локальными моделями облачная подписка не нужна.

## Проверка и пересборка

```sh
python -m pip install pytest
python -m pytest
```

Некоторые проверки зависят от операционной системы. GitHub Actions запускает выбранные проверки платформы. Фактически выполненные проверки выпуска и известные ошибки описаны в `docs/RELEASE_2026-11-10.md`.

Пересборка атласов в Git Bash: `sh atlas/build.sh`. Сборка сохраняет языковые словари и копирует страницы в хаб.

## 🦊 BlackFox ecosystem

| Project | What it is |
|---|---|
| [BlackFox Link](https://github.com/donkon773-afk/blackfox-link) | Several PCs as one local AI workstation: one LLM across machines, plus the BFCode agent |
| [BlackFox AI Workstation](https://github.com/donkon773-afk/BlackFoxAI-public) | Web platform for a cluster of local LLMs: hub, node agents, PWA |
| [OnePC Plus](https://github.com/donkon773-afk/OnePC-Plus) | Links your Windows PCs: files, programs, shared compute, remote windows, AI agent |
| [BlackFox Multi-Harness](https://github.com/donkon773-afk/BlackFox-Multi-Harness) | Android remote for Claude Code, Codex, Antigravity and Mistral Vibe on your PC |
| [Antigravity Remote](https://github.com/donkon773-afk/Antigravity-Remote) | Unofficial Android client for Google Antigravity on your PC |

Лицензия: [MIT](LICENSE).
