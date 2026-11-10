# Факты атласа TypeSafe — сверка с документацией

Снимок `docs.typesafe.ai`: **31.10.2026** (актуальная модель `jev-1.14.0`; предыдущий снимок —
30.09.2026, `jev-1.13.0`). Это конспект: текст документации не копируется, числа и названия — с
адресом страницы. Страницы берёт скрипт `fetch_docs.py` (`https://docs.typesafe.ai/<путь>.md`, список —
`pages.txt`, 81 страница) в локальный кэш `_snapshot/` вместе с индексом `_llms.txt` и схемой
`_openapi.json` (`https://api.typesafe.ai/openapi.json`, версия схемы 0.2.0). В git кэш не входит.
Полный индекс `https://docs.typesafe.ai/llms.txt` — 135 страниц (30.09 — 61); прирост в основном за
счёт справочников SDK. Удобные короткие адреса `docs.typesafe.ai/go/<имя>.md` (models, primitives,
images, jaggedness, api, python-sdk, js-sdk, patterns, cookbooks, advanced, how-to-build) — это
перенаправления 307 на обычные страницы.

Статус: **✔** сверено с текстом страницы · **≈** заявление TypeSafe, не проверено нами ·
**✖** в документации не найдено · **Δ** расхождение (с прошлым снимком, с PLAN.md или между
страницами документации) · **NEW** появилось после 30.09.2026.

## 0. Что изменилось с 30.09.2026 (коротко)

1. **Jev 1.14** (`jev-1.14.0`) выпущена 14.10.2026; `jev-latest` и `jev-preview` теперь указывают на неё.
   Jev 1.13 остаётся в списке моделей. Цена и пределы контекста у обеих одинаковые. — [models](https://docs.typesafe.ai/models)
2. **Изображения** в запросе (PNG/JPEG) — в state, instructions и criteria любых вопросов, через новое
   поле `assets` и заголовок `TypeSafe-Danger-Zone-Images: true`. Статус «dreamer-ready». Работают на 1.13 и 1.14. — [images](https://docs.typesafe.ai/images)
3. **Box** — четвёртый тип вопроса: рамка предмета на изображении. Только Jev 1.14. — [primitives/box](https://docs.typesafe.ai/primitives/box)
4. **Формулы confidence опубликованы** для Choice и Score (и мера `|2p − 1|` для Noul). Формула Score
   совпала со всеми 18 ответами Score в `examples.json`. — [confidence](https://docs.typesafe.ai/confidence)
5. **Лимиты скорости** больше не публикуются числом: они у каждой организации свои (консоль), измеряются
   в токенах и **запросах в секунду**. — [models](https://docs.typesafe.ai/models)
6. **Long context**: заголовок `TypeSafe-Danger-Zone-Long-Context: true` → 262k на запрос и на вопрос. — [models](https://docs.typesafe.ai/models)
7. **API**: справочник разбит на три страницы (System One, List models, Request rules and errors);
   новые коды ошибок 400, 413, 415; правила тела запроса и сжатие gzip/zstd. — [api/errors](https://docs.typesafe.ai/api/errors)
8. **SDK**: Python 0.7.5 и JS 0.7.0 (обе от 14.10.2026) — изображения и Box; JS требует Node.js 22+.
9. **Слабые места**: страница о 1.13 проверена заново 02.10.2026, пункт 8 заменён на «порядок вариантов
   Choice»; страницы о 1.14 нет (`go/jaggedness` → 1.13).
10. **Cookbook**: 25 рецептов (было 18), шесть разделов, новый раздел «Image processing».
11. **Хаб BlackFox** использует TypeSafe для триажа быстрого режима Sky (`sky_triage.py`, модель закреплена `jev-1.14.0`).

## 1. Модель, цена, лимиты

| Факт | Значение | Статус | Источник |
|---|---|---|---|
| Модели | **Jev 1.14** `jev-1.14.0` (с 14.10.2026) и Jev 1.13 `jev-1.13.0` | ✔ NEW | [models](https://docs.typesafe.ai/models) |
| Алиасы | `jev-latest` → `jev-1.14.0` (последний официальный, по умолчанию в SDK); `jev-preview` → `jev-1.14.0` (превью-сборки сейчас нет). 30.09 оба вели на `jev-1.13.0` | ✔ **Δ** | [models](https://docs.typesafe.ai/models) |
| Алиас «переезжает» | ответы могут измениться без правки кода; под подобранные пороги — указывать версию; поле `model` ответа даёт версию | ✔ | [models](https://docs.typesafe.ai/models) |
| Цена | $42 за 1 млрд входных токенов ($0,042 за 1 млн) у обеих версий; выходные бесплатны | ✔ (заявление TypeSafe) | [models](https://docs.typesafe.ai/models) |
| Контекст | per-request 64k (state + все вопросы); per-question 32k (state + любой один вопрос); отдельного предела на число вопросов нет | ✔ | [models](https://docs.typesafe.ai/models#context-length) |
| Long context | заголовок `TypeSafe-Danger-Zone-Long-Context: true`; оба предела 262k; та же цена; медленнее и менее точно; работает на 1.13 и 1.14 | ✔ NEW | [models](https://docs.typesafe.ai/models#long-context) |
| Лимиты скорости | у каждой организации свои, показаны в [консоли](https://console.typesafe.ai/rate-limits); единицы — токены/с и **запросы/с**; выше — custom/enterprise или форма заявки. Чисел на странице нет | ✔ **Δ** | [models](https://docs.typesafe.ai/models#rate-limits) |
| Лимиты на 30.09.2026 | сначала 250 000 ток/с и 1 200 запросов/мин, позже в тот же день 100 000 ток/с и 40 запросов/с (так стояло в атласе) | история | снимки 30.09 |
| Вход | таблица models: «Text» у обеих; текст: строка, JSON-объект или массив текстов, без звука и видео. Страница images: обе версии принимают изображения | ✔ **Δ** между страницами | [models](https://docs.typesafe.ai/models), [images](https://docs.typesafe.ai/images) |
| «Только текст» | ещё пишут [system-one](https://docs.typesafe.ai/concepts/system-one) («Images… not supported (yet)») и таблица models; [state](https://docs.typesafe.ai/concepts/state) убрал «Images» из списка неподдерживаемого | ✔ **Δ** | — |
| Языки | основной английский; другие, включая CJK, хуже — проверять на своих данных | ✔ | [models](https://docs.typesafe.ai/models#language-support) |
| Данные | не обучается на запросах клиентов; ZDR — для enterprise | ✔ | [models](https://docs.typesafe.ai/models), [legal](https://docs.typesafe.ai/legal) |
| `GET /v1/models` | имена (пока алиасы) с `description` и `release_date`; версионные ID принимаются и вне списка | ✔ | [models](https://docs.typesafe.ai/models), [api/list-models](https://docs.typesafe.ai/api/list-models) |
| Обучение | RLCD; одни веса для всех; без fine-tune/LoRA на данных клиента | ✔ | [models](https://docs.typesafe.ai/models#customizing-jev) |

## 2. API и SDK

| Факт | Значение | Статус | Источник |
|---|---|---|---|
| Эндпоинт | `POST https://api.typesafe.ai/v1/systemone`, `Authorization: Bearer <ключ>` | ✔ | [api/system-one](https://docs.typesafe.ai/api/system-one) |
| Страницы API | `/api` = System One (из OpenAPI), `/api/list-models`, `/api/errors`. Прежняя страница `/api` с примерами ответов (api#1–#4 в `examples.json`) переписана | ✔ **Δ** | [llms.txt](https://docs.typesafe.ai/llms.txt) |
| Тело запроса | обязательны `model`, `state`, `questions` (≥ 1); необязательно `assets` (≥ 1, «placeholder → Asset») | ✔ NEW | [openapi.json](https://api.typesafe.ai/openapi.json) |
| state | строка, объект или массив (`items: {}`); страница models — «массив текстов» | ✔ **Δ** | openapi, [state](https://docs.typesafe.ai/concepts/state) |
| instructions | строка, объект, массив или `null`; **по схеме необязателен** у всех типов | ✔ **Δ** (валидатор атласа требовал строку — теперь предупреждает) | openapi, [primitives/advanced](https://docs.typesafe.ai/primitives/advanced) |
| Choice | `criteria` — объект, 1–255 вариантов; описание — строка, объект, массив или `null` (тогда судит по имени) | ✔ | openapi, [primitives/choice](https://docs.typesafe.ai/primitives/choice) |
| Score | `criteria` — массив, **1–10 уровней** (страница: «должно быть хотя бы два»); уровень — строка, объект или массив | ✔ NEW (максимум 10) | openapi, [primitives/score](https://docs.typesafe.ai/primitives/score) |
| Noul | `criteria` необязателен: `{true, false}`, значения — строка, объект, массив или `null` | ✔ | openapi, [primitives/noul](https://docs.typesafe.ai/primitives/noul) |
| Box (запрос) | `type: "box"`, `instructions` (что найти и на каком изображении); **criteria нет**; нужен заголовок images | ✔ NEW | [primitives/box](https://docs.typesafe.ai/primitives/box), openapi `BoxQuestion` |
| Box (ответ) | `type`, `box{top, bottom, left, right}` — доли от 0 до 1 от левого верхнего угла (top/bottom — высоты, left/right — ширины), `left < right`, `top < bottom`; `confidence` 0–1 **или `null`**; каждая координата — «ожидаемое значение предсказанного положения края» | ✔ NEW | primitives/box, openapi `BoxAnswer` |
| Ответ | `model` (версия, может отличаться от алиаса), `answers` по id, `usage{input_tokens, output_tokens}` | ✔ | openapi |
| Ссылка на поле state | путь в обратных кавычках в instructions: `` `ticket.messages[0].text` `` — теперь есть раздел «Reference specific fields» | ✔ (было ≈) | [primitives](https://docs.typesafe.ai/primitives#reference-specific-fields) |
| Правила тела | ≤ 32 МиБ (заголовки не в счёт); UTF-8 без BOM; вложенность ≤ 64 в state, instructions, criteria; только конечные числа (NaN, Infinity, 1e400 — нельзя) | ✔ NEW | [api/errors](https://docs.typesafe.ai/api/errors) |
| Сжатие | `Content-Encoding: gzip` (`x-gzip`) или `zstd`, один слой, окно zstd ≤ 8 МиБ; 32 МиБ — до и после распаковки | ✔ NEW | api/errors |
| Ошибки | 400 (правила тела; `max_tokens_exceeded`; картинки без заголовка или отклонённые), 401, 413 (> 32 МиБ, размеры картинок), 415 (сжатие), 422 (валидация), 429 (лимит), 529 (перегрузка). Повторять — только 429/529 с экспоненциальной паузой | ✔ **Δ** (было 401/422/429/529) | api/errors, images |
| Python SDK | `typesafe-sdk`, Python ≥ 3.10; **0.7.5 (14.10.2026)**: `Image`, `Box`, `attach_assets`, zstd по умолчанию; 0.7.0 — pydantic, `response_model`. `system_one(..., model=, extra_headers=)`; ответы `nouls`, `choices`, `scores`, **`boxes`** | ✔ NEW | [sdk/python/changelog](https://docs.typesafe.ai/sdk/python/changelog), [clients/sync](https://docs.typesafe.ai/sdk/python/api/clients/sync) |
| JS SDK | `@typesafe-ai/sdk`; **0.7.0 (14.10.2026)**: Node.js ≥ 22, `image()`, `Image.fromBase64()`, `withAssets`, `box()`, zstd с 1 КиБ на Node 22.15+; `client.systemOne({state, questions})`, помощники `noul()`, `choice()`, `score()` | ✔ NEW | [sdk/javascript](https://docs.typesafe.ai/sdk/javascript), [changelog](https://docs.typesafe.ai/sdk/javascript/changelog) |
| JS: Node | quickstart: «Node.js 20 or later»; SDK и журнал: 22+ | **Δ** между страницами | [quickstart](https://docs.typesafe.ai/introduction/quickstart) |
| JS: Box | справочник `box()` и журнал советуют модель `jev-preview` (так было в день выхода); сейчас `jev-latest` тоже 1.14 | **Δ** устаревшая формулировка | [functions/box](https://docs.typesafe.ai/sdk/javascript/api/functions/box) |
| Навык для агентов | `claude plugin install typesafe@typesafe-ai` или `npx skills add typesafe-ai/skills --skill typesafe-ai`; локально установлена версия 0.6.2 (23.10.2026) | ✔ | [agent-skill](https://docs.typesafe.ai/agent-skill) |
| CORS | `access-control-allow-origin` только для `https://console.typesafe.ai` | проверено 28.09.2026, в этом запуске не повторялось | PLAN §3 п. 6 |

## 3. Изображения и Box (NEW)

Источники: [images](https://docs.typesafe.ai/images), [primitives/box](https://docs.typesafe.ai/primitives/box), openapi `Asset`, снимок 31.10.2026.

| Факт | Значение | Статус |
|---|---|---|
| Статус | «Dreamer-ready»: не готово для production, годится для прототипов; формат, ответы и лимиты могут меняться между релизами | ✔ ≈ |
| Включение | заголовок `TypeSafe-Danger-Zone-Images: true` в каждом запросе с картинкой или Box; без него — 400 | ✔ |
| Версии | изображения — Jev 1.13 и 1.14; Box — только 1.14 | ✔ |
| Где картинка | в state, в instructions (только этого вопроса), в criteria (варианты Choice, уровни Score, true/false Noul — примерами-картинками) | ✔ |
| `assets` | карта «ссылка → Asset»; `type` (необязателен, только `"image"`), `part` (имя части multipart) или `data_base64` + `format` (`png`, `jpg`, `jpeg`, строчными); при обоих берётся `part` | ✔ |
| Ссылки | ищутся как текст в любых строках (не в ключах объектов); целое значение — сначала; без пересечений, слева направо; каждое упоминание добавляет картинку снова; ссылка ≤ 1024 байт, все ≤ 65 536 байт, не пустая; совет — новый UUID на каждую картинку; не упомянутое вложение → 400 | ✔ |
| Multipart (рекомендуется) | первая часть `request` (JSON), части-файлы `image/png`, `image/jpeg`, `image/jpg`, `application/octet-stream`; одна часть — одно вложение; base64 увеличивает размер примерно на треть | ✔ |
| Пределы | PNG/JPEG без анимации; файл ≤ 16 МиБ; каждая сторона 280–1568 px; площадь 78 400–2 458 624 px; тело ≤ 32 МиБ; все картинки после обработки ≤ 32 МиБ; «расширенный» запрос ≤ 32 МиБ; границы включены; вне пределов — отказ всего запроса, без уменьшения | ✔ |
| Подготовка | уменьшить до 1568 по длинной стороне (12 Мп фото → 1568 × 1176); повернуть пиксели (EXIF удаляется и не применяется); baseline JPEG | ✔ |
| Токены | картинки — входные токены по обычной цене, входят в `usage.input_tokens` и в контекст; оценка числа токенов — «скоро» | ✔ |
| Box: нет «не найдено» | рамка возвращается всегда → парный Noul «есть ли X на изображении?» в том же запросе | ✔ |
| Box: одна рамка | один предмет на вопрос; несколько — по вопросу на каждый; одинаковые — описать различие или Choice `none/one/several` | ✔ |
| Box: мелкие предметы | сначала найти область (Choice по плиткам), затем Box на плитке и пересчёт в доли всего снимка | ✔ |
| Box: confidence | рекомендованного порога нет; в примере кода `MIN_CONFIDENCE = 0.6`, `PAD = 0.05`; при низкой уверенности — спросить по увеличенной вырезке или расширить рамку | ✔ |
| Пример ответа | кружка: `top 0.25, bottom 0.82, left 0.44, right 0.84`, `confidence 0.92`, `jev-1.14.0`, usage 290/21 | ✔ (в `examples.json`) |
| feeder_watch | запуск `jev-1.14.0` 15.10.2026: «самая левая/правая птица» — обе рамки на кардинале (0,76 и 0,32); по виду — кардинал 0,84, дятел 0,36 (left 0,59–0,73); пустой кадр: Noul 0,07, рамка всё равно есть, confidence 0,14 | ✔ (в `examples.json`, kind: prose) |

## 4. Скорость и цена — заявления TypeSafe (подавать как заявления)

| Заявление | Статус | Источник |
|---|---|---|
| «Most calls complete in about 100 ms» | ≈ | [how-to-build](https://docs.typesafe.ai/concepts/how-to-build-with-system-one) |
| «150ms» (real-time) | ≈ | [use-case-map](https://docs.typesafe.ai/concepts/use-case-map) |
| 13 вопросов одним вызовом: $0,000497 и 0,27 с против $0,006090 и 2,71 с (13 вызовов); подпись рецепта — «12.2x cheaper and 10.0x faster» | ≈ измерение авторов; числа те же, что 30.09 | [cookbooks/parallel_questions](https://docs.typesafe.ai/cookbooks/parallel_questions) |
| То же на странице primitives — «11.5x cheaper and 9.6x faster» | ≈ **Δ** между страницами | [primitives](https://docs.typesafe.ai/primitives) |
| Long context «slower and less accurate» | ≈ | [models](https://docs.typesafe.ai/models#long-context) |
| «в 238 раз дешевле», «193,6× быстрее» (PLAN §5) | **✖** в docs не найдено | — |

## 5. Слабые места

Источник — [model-jaggedness/jev-1.13](https://docs.typesafe.ai/model-jaggedness/jev-1.13), **проверена авторами 02.10.2026** (30.09 — 17.09.2026).
Страницы о **Jev 1.14 нет**: `https://docs.typesafe.ai/model-jaggedness/jev-1.14.md` → 404, `go/jaggedness.md` → 307 на 1.13 (проверено 31.10.2026).
Девять режимов: 1 буквальное чтение · 2 математика и числа (счёт, числовые представления, интерполяция между
уровнями Score) · 3 даты · 4 косвенность · 5 большой нерелевантный state · 6 враждебный контент ·
7 противоречие instructions и criteria · **8 порядок вариантов Choice (NEW, вместо «структурных
инвариантов»: Jev 1.13 иногда тянется к первому варианту — переставлять и проверять)** · 9 генерация.
**Δ** Из страницы удалены примеры чисел старого пункта 8 (Noul 0,22 против Choice 0,01/0,99, confidence 0,97;
пара `refund` 0,72 + `not_refund` 0,47 = 1,19) — в атласе они больше не цитируются.
Изображений и Box страница не касается; их ограничения — §3.

## 6. Формулы confidence

### Choice — опубликована
`confidence = (p_max − 1/n) / (1 − 1/n) = (n·p_max − 1)/(n − 1)` ([confidence](https://docs.typesafe.ai/confidence#choice)).
Сверка со всеми 10 ответами Choice в `examples.json` (`check_choice_formula.py`): расхождений 0 при допуске 0,011.
Там же — две простые альтернативы: `p_max` и отношение `p_max / p_second`.

### Score — опубликована (NEW; 30.09 считалась неизвестной)
`confidence = max(0, 1 − Σ p_i·|i − m| / MAD_unif)`, `MAD_unif = (1/n)·Σ|i − (n−1)/2|`, m — самый вероятный
уровень ([confidence](https://docs.typesafe.ai/confidence#score)). Примеры страницы: (0; 0,5; 0,5) → 0,25,
(0,5; 0; 0,5) → 0. Сверка: все 18 ответов Score в `examples.json` — ошибка ≤ 0,007, включая точки, которые
30.09 «не подходили» под формулу Choice (4 уровня [.48, .52] → 0,52; 5 уровней [.14, .86] → 0,89 при расчёте 0,883).
`score_confidence_search.py` — опубликованная формула первой строкой: 10/10.

### Noul — мера по желанию
Поля нет; для единого порога с Choice документация предлагает `|2p − 1|`; стартовые пороги 0,7 «да» и 0,3 «нет».

### Box — не опубликована
`confidence` у Box приходит от сервиса, формулы нет, может быть `null`.

## 7. Cookbook

[cookbooks](https://docs.typesafe.ai/cookbooks): **25 рецептов** (30.09 — 18), шесть разделов: LLMs and agents (6), Classification (3),
Extraction (5), Search and matching (4), Techniques (4), Image processing (3).
Новые (7): `basic_memory` (Noul-«привратник» + Choice), `twitch_chat_filter` (Choice + 2 Noul на сообщение),
`cart_from_primitives` (цикл Choice), `intelliprompter` (Score на каждый пункт), `reading_scanned_documents`
(Noul + Box + Choice «unreadable»), `ocr_confidence_bounding_boxes` (Box + Noul, проверка по вырезке),
`feeder_watch` (Noul + Choice + Box по кадрам). Примитивы — по коду рецептов (`grep` по снимку).
Многие рецепты теперь запущены на `jev-1.14.0` (метки «Numbers below came from jev-1.14.0 on 2026-10-15/29»).

## 8. Хаб BlackFox: триаж Sky (сверено с кодом 31.10.2026)

Источники: `sky_triage.py`, `CLUSTER_MANUAL.md` (раздел Sky) в корне рабочей копии; папка `data/` хаба не читалась.
* Включение `settings.sky.triage = typesafe` (по умолчанию `off`); при `approve = confirm` не вызывается.
* Модель `DEFAULT_MODEL = "jev-1.14.0"` (закреплена: алиас сменил бы ответы); один запрос, `state = {"task": …}`.
* Вопросы: `needs_fresh_facts`, `needs_deep_reasoning` (Noul с criteria true/false), `work_kind` (Choice: solve, research, recall, review).
* `decide()`: recall → облако; оба Noul ≤ 0,3 → локально; любой ≥ 0,7 → облако; иначе «не решено» → облако. Пороги `YES, NO = 0.7, 0.3`.
* Приватность: тот же текст, что облачному агенту (после лимита и `redact`); ещё один получатель; ошибка API — не ответ, в аудит идёт только код HTTP.
* Только stdlib, HTTP API без SDK; ключ — `POST /api/sky/key {agent_id: "typesafe"}` или `TYPESAFE_API_KEY`; `triage_timeout_s` 1–30 с.
* В атласе повторено как `TSPatterns.routeSkyTriage` (станция 19), тесты — `tests/patterns.test.js`.

## 9. Что лежит в `examples.json`

28 записей «запрос → ответ», у каждой `url` страницы и `snapshot`:
* 24 записи снимка **30.09.2026** (собраны `extract_examples.py` из виджетов и json-блоков, которых в
  нынешнем Markdown-экспорте нет — поэтому заморожены). У каждой поле `current` — нашлись ли её числа на
  странице снимка 31.10. Не нашлись у 8: `api#1–#4` (страница API переписана), `introduction_quickstart#1`
  (в quickstart новый тикет), `primitives_score#widget2–4` (виджет больше не попадает в Markdown).
* 4 записи снимка **31.10.2026** (`extract_box_examples.py`): `introduction_quickstart#2026-10` (новый
  тикет, ответ `jev-1.13.0`), `primitives_box#mug` (Box, `jev-1.14.0`), `cookbooks_feeder_watch#position`
  и `#species` (Box, kind: prose — напечатанный вывод рецепта; ссылка на кадр условная, файлов изображений
  в документации нет).
`js/ts-examples.js` пересобирается тем же скриптом. Пересборка: `python typesafe/data/fetch_docs.py`,
затем `python typesafe/data/extract_box_examples.py`.

## 10. Расхождения с PLAN.md и решения атласа

1. Noul имеет необязательный `criteria` (было в прошлой сверке) — учтено.
2. «В 238 раз дешевле», «193,6× быстрее» — источника нет (§4).
3. Рецептов 25, не 20 и не 18 (§7).
4. Новый тип Box — новая станция **06b** (без перенумерации станций 07–22, чтобы не ломать ссылки).
5. Живой режим тренажёра отправляет только текстовые запросы: `proxy.py` пересылает JSON и не передаёт
   заголовки `TypeSafe-Danger-Zone-*`. Запросы с картинками, Box и long context тренажёр проверяет и
   показывает кодом, но не отправляет.

## 11. Playground

Экран Playground сверен пользователем в Chrome 28.09.2026 — см. [../ref/playground.md](../ref/playground.md).
Поддержку изображений в Playground в этом запуске не проверяли (вход в консоль агенту недоступен).
