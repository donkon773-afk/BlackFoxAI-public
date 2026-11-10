#!/bin/sh
# Сборка атласов из исходников src/.
#   index.html          — локальная версия: кодировка, viewport, ссылки между атласами относительные
#   index.publish.html  — версия для публикации на claude.ai (ссылки на опубликованные страницы)
# Запуск из Git Bash:  sh build.sh            — все три атласа
#                       sh build.sh neural     — только один: neural | cluster | typesafe
#                       sh build.sh hub        — выложить собранные атласы во вкладку «Атласы» хаба (web/atlas/)
set -e
cd "$(dirname "$0")"
ONLY="${1:-all}"
want() { [ "$ONLY" = all ] || [ "$ONLY" = "$1" ]; }
NEURAL_URL='../neural/index.html'
CLUSTER_URL='../cluster/index.html'
# URL опубликованного атласа TypeSafe (опубликован 30.09.2026, TS-12); пустое значение вырезает ссылку на него из publish-версий
TYPESAFE_URL='../typesafe/index.html'
HEAD='<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">'

# Ссылка на TypeSafe в исходниках — относительная, между маркерами <!--ts-link--> и <!--/ts-link-->.
# publish: подставить опубликованный адрес, а пока его нет — вырезать маркерный кусок целиком.
ts_publish() {
  if [ -n "$TYPESAFE_URL" ]; then sed -E -e "s#../typesafe/index.html#$TYPESAFE_URL#g" -e 's#<!--/?ts-link-->##g'
  else sed -E -e 's#<!--ts-link-->.*<!--/ts-link-->##'
  fi
}
# local: относительная ссылка остаётся, маркеры убираем.
ts_local() { sed -E -e 's#<!--/?ts-link-->##g'; }

# Атлас нейросети
if want neural; then
# порядок: основы и история (p1) → архитектуры (p1b) → путь токена (p2) → создание и обучение (p3a) → дообучение (p3b) → память и железо (p3) → работа с моделями (p4) → мастерская и тест (p4b) → справочник (p5)
cat neural/src/p1.html neural/src/p1b.html neural/src/p2.html neural/src/p3a.html neural/src/p3b.html neural/src/p3.html neural/src/p4.html neural/src/p4b.html neural/src/p5.html > neural/.raw.html
ts_publish < neural/.raw.html > neural/index.publish.html
{ echo "$HEAD"; ts_local < neural/.raw.html | sed "s#$CLUSTER_URL#../cluster/index.html#g"; } > neural/index.html
rm neural/.raw.html
fi

# Атлас кластера (style.css = общие стили атласа + компоненты кластера)
if want cluster; then
cat neural/style.css cluster/src/cluster.css > cluster/style.css
cat cluster/src/c1.html cluster/src/c2.html cluster/src/c3.html cluster/src/workspace.html cluster/src/c4.html > cluster/.raw.html
ts_publish < cluster/.raw.html > cluster/index.publish.html
{ echo "$HEAD"; ts_local < cluster/.raw.html | sed "s#$NEURAL_URL#../neural/index.html#g"; } > cluster/index.html
rm cluster/.raw.html
# в локальной версии данные тоже ссылаются на локальный атлас
sed "s#$NEURAL_URL#../neural/index.html#g" cluster/src/data.js > cluster/js/data.js
fi

# Атлас TypeSafe (общее ядро и базовые стили — как у двух других атласов)
if want typesafe; then
mkdir -p typesafe/js
cat neural/js/core.js > typesafe/js/core.js
cat neural/style.css typesafe/src/typesafe.css typesafe/src/patterns.css > typesafe/style.css
{ cat typesafe/src/t1.html typesafe/src/t2.html typesafe/src/patterns.html typesafe/src/t3.html typesafe/src/t4.html; } | sed -e "s#../neural/index.html#$NEURAL_URL#g" -e "s#../cluster/index.html#$CLUSTER_URL#g" > typesafe/index.publish.html
{ echo "$HEAD"; sed -e "s#$NEURAL_URL#../neural/index.html#g" -e "s#$CLUSTER_URL#../cluster/index.html#g" typesafe/index.publish.html; } > typesafe/index.html
fi
# Вкладка «Атласы» хаба: копия локальных сборок в web/atlas/ и каталог library.json
python localize.py
if want hub; then
  python sync_hub.py
fi
echo "готово: $ONLY"
