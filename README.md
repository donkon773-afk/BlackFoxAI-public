# BlackFox AI Workstation

Русский · [English](README_EN.md)

Веб-платформа для кластера локальных языковых моделей. Один хаб объединяет ваши компьютеры и их серверы моделей (llama.cpp, LM Studio, Ollama, vLLM и любые серверы с OpenAI-совместимым API). В браузере доступны чат, модели, телеметрия, задачи, память и среда разработки.

**Хаб переписан на Rust.** Это одна программа `bf-hub.exe` с веб-интерфейсом внутри, самому хабу Python не нужен. Прежняя версия на Python сохранена в ветке [`python-hub`](https://github.com/donkon773-afk/BlackFoxAI-public/tree/python-hub) и больше не развивается.

> **Состояние: экспериментальная версия 0.1.0.** Собирается и проверяется только на Windows 10/11 x64. Возможны недоработки.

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

Снято на демонстрационных данных.

**Терминал: схема сети и узлы**

![Терминал: схема сети и узлы](docs/screenshots/terminal.png)

**Узлы и телеметрия**

![Узлы и телеметрия](docs/screenshots/nodes.png)

**Оркестратор моделей**

![Оркестратор моделей](docs/screenshots/orchestrator.png)

**86 инструментов без ИИ**

![86 инструментов без ИИ](docs/screenshots/toolbox.png)

**Встроенная справка**

![Встроенная справка](docs/screenshots/help.png)

**Интерактивные атласы**

![Интерактивные атласы](docs/screenshots/atlases.png)

## 📚 Учебный материал

Как устроена вся экосистема BlackFox: 21 проект, история, замеры, уроки и задачи с ответами. Читать: [русский](docs/guide/README.ru.md) · [English](docs/guide/README.md) · [українська](docs/guide/README.uk.md). Там же лежит интерактивный атлас, один файл на язык. Для Windows есть [программа с атласом внутри](atlas-app/README.ru.md).

## Возможности

- **Узлы и модели**: компьютер добавляется одной командой; видны процессор, память, видеокарта и запущенные модели; llama.cpp запускается и останавливается по сохранённым профилям; модели GGUF скачиваются из интерфейса.
- **Чат и оркестрация**: чат с любым узлом или совместная работа нескольких моделей — черновики, проверка, общий ответ. Облачные модели необязательны и работают с вашими ключами.
- **Среда разработки**: терминал, сессии кода в отдельных рабочих копиях Git, подтверждение команд перед запуском.
- **Память, файлы и задачи**: общая память с поиском, вложения (PDF, Office, архивы), очередь задач с историей.
- **Шлюз MCP**: подключение Claude, Codex и других клиентов MCP по токенам с ограниченными правами. По умолчанию выключен.
- **Учётные записи и защита**: роли, сессии, подписанные команды узлам, журнал безопасности с контролем целостности, взаимный TLS между хабом и узлами (по желанию).
- **Интерфейс**: русский, английский и украинский; на телефоне работает как PWA. Три интерактивных атласа: нейросетей, BlackFox и Jev.

## Требования

| | |
|---|---|
| Хаб | Windows 10/11 x64 |
| Узлы Windows | Windows 10/11 x64, `bf-agent.exe` (Python не нужен) |
| Узлы macOS и Linux | Python 3.9+, агент на Python из папки `python-agent/` |
| Другие устройства | связь с хабом и узлами рассчитана на [Tailscale](https://tailscale.com/) |
| Модели | свой сервер моделей или llama.cpp на узле; модели в поставку не входят |
| Сборка | Rust 1.95+ и Visual Studio Build Tools с компонентом C++ |

## Сборка

```powershell
git clone https://github.com/donkon773-afk/BlackFoxAI-public
cd BlackFoxAI-public
cargo build --release --locked -p bf-hub -p bf-agent
```

Программы появятся в `target\release`: `bf-hub.exe` и `bf-agent.exe`. Держите их в одной папке: хаб ставит и обновляет узлы Windows тем `bf-agent.exe`, который лежит рядом с ним.

## Запуск

```powershell
.\bf-hub.exe          # порт 8765
.\bf-hub.exe 9000     # другой порт
```

1. При первом запуске хаб напечатает одноразовый код настройки `BFS-…`.
2. На этом же компьютере откройте `http://127.0.0.1:8765/`, введите код и задайте пароль владельца.
3. Откройте «Админ» → «Подключение к платформе», нажмите «Добавить узел» и выполните показанную команду на другом компьютере.

Данные лежат в папке `data\` рядом с программой (или в `BLACKFOX_DATA`). Храните её и резервные копии приватно. Остановка — Ctrl+C. Забыли пароль — `bf-hub.exe --reset-auth` на компьютере хаба.

По умолчанию хаб принимает подключения только со своего компьютера и из вашей сети Tailscale. Доступ из локальной сети выключен, пока вы не разрешите его в настройках. Не открывайте порт в интернет.

### Узлы macOS и Linux

Агента на Rust для этих систем пока нет. Положите `node_agent.py` и `shield.py` из `python-agent/` рядом с `bf-hub.exe` — окно «Добавить узел» покажет команду и для macOS и Linux. Без этих файлов оно покажет причину.

## Честные ограничения

- Хаб собирается и проверяется только на Windows x64. В коде есть ветки для Unix, но хаб на macOS и Linux не проверялся.
- Узлы macOS и Linux работают на прежнем агенте на Python.
- Агентные системы в этот репозиторий не входят. Для них и для вкладки лаборатории на компьютере хаба нужен Python.
- Раздел «Arma 3» в открытую версию не входит.
- Часть разделов управляет внешними программами, которых в поставке нет: радиоприёмники SDR, офлайн-карты, виртуальная машина «Мастерская», Blender и draw.io.
- Атлас BlackFox описывает прежний хаб на Python. Закрытые главы о системной безопасности заменены надписью `[Данные Удалены]SCP`. Английские тексты переведены машинно и затем исправлены.
- Комментарии в коде и большая часть заметок для разработчиков — на русском.
- Это любительский проект. Независимой проверки безопасности не было.

## Переход с версии на Python

Хаб на Rust читает ту же папку `data` и продолжает обслуживать узлы с агентом на Python. Остановите прежний хаб, сделайте копию `data` и запустите `bf-hub.exe` с переменной `BLACKFOX_DATA`, указывающей на эту папку. Не удаляйте копию, пока не убедитесь, что всё работает.

## Состав репозитория

| Папка | Что внутри |
|---|---|
| `hub/crates` | хаб: `bf-hub`, хранилища `bf-db` и `bf-store`, протокол `bf-proto` |
| `hub/web` | веб-интерфейс, вшивается в `bf-hub.exe` |
| `hub/defaults`, `hub/registry` | настройки по умолчанию и каталоги |
| `crates/bf-agent`, `crates/bf-core` | агент узла для Windows |
| `link/crates` | общие библиотеки из [BlackFox Link](https://github.com/donkon773-afk/blackfox-link) |
| `python-agent` | агент узла для macOS и Linux |

Тесты: `cargo test --locked`.

## 🦊 BlackFox ecosystem

| Project | What it is |
|---|---|
| [BlackFox Link](https://github.com/donkon773-afk/blackfox-link) | Several PCs as one local AI workstation: one LLM across machines, plus the BFCode agent |
| [BlackFox AI Workstation](https://github.com/donkon773-afk/BlackFoxAI-public) | Web platform for a cluster of local LLMs: one-file hub in Rust, node agents, PWA |
| [OnePC Plus](https://github.com/donkon773-afk/OnePC-Plus) | Links your Windows PCs: files, programs, shared compute, remote windows, AI agent |
| [BlackFox Multi-Harness](https://github.com/donkon773-afk/BlackFox-Multi-Harness) | Android remote for Claude Code, Codex, Antigravity and Mistral Vibe on your PC |
| [Antigravity Remote](https://github.com/donkon773-afk/Antigravity-Remote) | Unofficial Android client for Google Antigravity on your PC |

Лицензия: [MIT](LICENSE). У сторонних компонентов свои лицензии: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
