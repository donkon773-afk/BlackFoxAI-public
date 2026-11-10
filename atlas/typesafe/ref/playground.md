# Playground TypeSafe — как устроен экран (сверка 28.09.2026)

Смотрели в Chrome пользователя (вход выполнен, Cloudflare пройден им самим),
`console.typesafe.ai/playground`. Часть надписей Chrome переводил машинно,
оригинальные английские названия восстановлены там, где они видны.
Снимки не сохраняем: в интерфейсе видны имя и организация пользователя.

## Консоль

- Левое меню: **Home**, **Playground**, **Usage**, **API Keys**, **Docs ↗**.
  Внизу — баланс аккаунта ($0,00 на момент сверки) и профиль.
- Home: крупная кнопка перехода в Playground; карточки «TypeSafe in action»
  (рецепты из cookbook: parallel questions, SDE cascade…); блок настройки
  агента — «скопировать подсказку для агента» и `SKILL.md`.

## Playground — три зоны

Верхняя строка: заголовок Playground, кнопки **Clear** (очистить; Chrome перевёл
как «Прозрачный»), **Share** (поделиться), два переключателя раскладки
(панели рядом / одна над другой).

1. **State** (слева сверху). Редактор с нумерацией строк, два режима —
   текст (иконка ≡) и JSON (иконка `</>`). Заготовка:
   `{"example_state": "Add context for TypeSafe to evaluate"}`.
2. **Questions** (слева снизу). JSON-редактор, кнопка **Format**, счётчик
   вопросов (ⓘ 0). В пустом объекте — подсказка «Select primitive type · Docs»
   с тремя вариантами:
   | Тип | Подпись | Пример |
   |---|---|---|
   | Noul | Evaluate how true something is | `Is `food` a sandwich?` |
   | Score | Set up a rubric to grade with | `How much did `subject` contribute?` |
   | Choice | Ask a multiple choice question | `What color is `object`?` |
   Обратные кавычки в примерах — ссылка на поле state по имени
   (см. документацию «Reference specific fields»).
3. **Нижняя строка**: `+` (добавить вопрос), выбор модели (`jev-latest`),
   кнопка **Run request** (`Ctrl+↵`).

Справа — панель примеров (закрывается ×):
- «Learn TypeSafe» → **пошаговые уроки**, по одному на примитив:
  - Noul — «Is a hot dog a sandwich?» (разрешить извечный спор);
  - Choice — «What color is the sky?» (выйти за рамки синего);
  - Score — «Can monkeys create works of art?» (реальное судебное дело).
- **Примеры из реальной жизни**: проверка резюме (кандидат на инженерную
  должность), аудит агентов поддержки (сеанс чата с оператором), LLM guardrails
  (попытки взлома и оценка вреда).

## Урок Noul «Is a hot dog a sandwich?» (конец урока)

Урок — пошаговый тур поверх Playground: карточка «Lesson walkthrough · Noul»,
кнопки «Skip to end» / «Start», дальше шаги с «← Previous» / «Next», в конце «Finish».
Хлебные крошки: `Playground / Is a hot dog a sandwich? ⌃` (переключатель уроков).

- **State** (JSON-режим):
  `{"food": "Ice cream sandwich", "definition": "An ice cream sandwich is a frozen dessert with a layer of ice cream between two cookies, wafers, or thin pieces of cake."}`
  Рядом со значением `food` — чип **Update ▾**: выпадающий список готовых
  значений поля. Урок предлагает менять продукт и запускать заново.
- **Questions**: Noul с **критериями `true`/`false`** (у Noul они тоже бывают):
  ```json
  {"is_sandwich": {"type": "noul", "instructions": "Is `food` a sandwich?",
    "criteria": {"true": "A sandwich is a food dish where a filling, such as meat, cheese, vegetables, or spread, is placed between structural starch",
                 "false": "The food has no bread enclosing a filling or uses only a single slice of bread, or uses a non-bread wrapper such as a tortilla, wafer, or cookie."}}}
  ```
- **Панель ответа** (справа, заменяет панель примеров): заголовок «Response»,
  метка **Preview** — «Run the request to see the result». До запуска это
  таблица «Key & instructions | Primitive type»: строка `is_sandwich`, её
  instructions, тип `Noul`. После запуска в той же таблице появляются ответы.
- Нижняя строка во время урока: «Revert» (вернуть исходный запрос урока) и **Run request**.
- Итог урока: TypeSafe не поддался слову «sandwich» в «ice cream sandwich», то
  есть отвечает по критериям, а не по названию. Следующий шаг — менять
  продукты через Update и запускать снова.

### Шаги урока (восстанавливаются с конца кнопкой Previous)

Подлинные английские надписи (перевод отключён): меню Home · Playground ·
Usage · API Keys · Documentation; Balance; внизу Revert · Run request (Ctrl+↵);
пустая панель ответа — «Run request to see output» + «View example requests».

- **Шаг 1 «Introduction · The Noul primitive»**: карточка — в этом уроке
  TypeSafe ответит на один из самых вечных вопросов человечества: «Is a hot dog
  a sandwich?». Подсказка действия: «Add the question». В пустом редакторе
  вопросов — **чип-вставка** `{ + "Is hotdog a sandwich?" }`: щелчок вставляет
  заготовку вопроса (ключ `is_sandwich` и instructions).
- **Шаг 2 «Create request · Set question type»**: state — заготовка, вопрос
  `{"is_sandwich": {"type": [Primitive ▾], "instructions": "Is hotdog a sandwich?"}}` —
  значение `type` выбирается **чипом-списком Primitive ▾** прямо в JSON.
  Смысл шага: вопрос всегда типизирован, так модель знает форму ответа; берём
  Noul — «насколько это верно». Чек-лист: ☐ Select Noul as question type,
  ☐ Run request. Предыдущий шаг ставит ключ и instructions (см. ниже, если записан).

- **Шаг 3 «View response · Review the answer»** (дальше, до заключения,
  шаги не записаны: чтобы открыть их, нужно выполнять запросы):
  state ещё пустой (заготовка), вопрос без критериев:
  `{"is_sandwich": {"type": "noul", "instructions": "Is hotdog a sandwich?"}}`,
  под ним чип **+ Criteria**. Текст шага: модель «rather unsure» — уточним,
  что в нашем вопросе значит «сэндвич». В карточке шага — **чек-лист действий**
  пользователя: ☐ Add criteria, ☐ Run request (галочки ставятся по мере
  выполнения). Панель ответа пустая: «Run the request to see the result» и
  кнопка «View request examples». Счётчик у Questions подсвечен красным.
- **Приём урока:** сначала задать вопрос «в лоб» и увидеть неуверенность
  (Noul около середины) → добавить критерии true/false → уверенный ответ →
  вынести продукт в state (`food` + `definition`) и ссылаться на него
  `` `food` `` → проверить на «ловушке» (ice cream sandwich).

**Не видели:** как выглядит сам ответ после Run request (баланс $0, запрос не
запускали), уроки Choice и Score, примеры из жизни, страницы Usage и API Keys.

## Что это значит для тренажёра (TS-4, TS-5)

- Раскладка та же: State · Questions · строка запуска с моделью, панель примеров
  справа, переключатель раскладки, Format, Clear. Share в атласе — ссылка с
  запросом в `#hash`, без сервера.
- Подсказка трёх типов с примерами — в пустом редакторе вопросов.
- Три урока-примитива и три примера из жизни — в библиотеку примеров. Ответы
  к ним берутся только из реальных запусков: из документации или из живого
  режима. Подменять их выдуманными числами нельзя.
- Баланс $0 → живой режим (TS-5) нужно проверить на платность запроса.
- Уроки атласа строятся по той же схеме: state с полем-переменной и
  переключателем готовых значений (как Update ▾) → один атомарный вопрос с
  критериями → предпросмотр «ключ, инструкция, тип» до запуска → вывод урока.
  Вывод опирается на реальные ответы, а для значений без записанного ответа
  показывается предпросмотр без чисел.
- Панель ответа до запуска показывает предпросмотр структуры: какие ключи и
  какого типа вернутся. Это делается без модели, и в офлайн-тренажёре так тоже можно.
