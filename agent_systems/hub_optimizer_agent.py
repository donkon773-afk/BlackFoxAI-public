#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
hub_optimizer_agent — агент-оптимизатор для BlackFox AI Workstation (BlackFoxHub/3.0).

Назначение
----------
Модуль наблюдает за состоянием кластера хаба (узлы, телеметрия, модели,
режимы оркестрации) и принимает решения по оптимизации:

  1. Скоринг узлов          — интегральная оценка «здоровья» каждого узла
                              (доступность, задержка, запас GPU/RAM, температуры).
  2. Маршрутизация задач    — выбор лучшего узла под класс задачи
                              (chat / code / redteam / vision / review / analysis)
                              с учётом exec_enabled, vision, объёма VRAM.
  3. Выбор режима           — рекомендация режима оркестрации
                              (single / council / pipeline / hybrid) под задачу
                              и текущее число здоровых узлов.
  4. Аномалии               — офлайн-узлы, выключенные LLM, перегрев,
                              давление на память, модель не влезает в VRAM.
  5. Отчёт                  — JSON для программной обработки + текстовое
                              резюме для человека (в чат хаба или в тред).

Модуль не выполняет действий сам: он либо вызывается из кода хаба как
библиотека, либо работает как CLI-скрипт / шаг пайплайна (stdin → stdout).
Применение решений (перезапуск узлов, смена модели, смена режима) остаётся
за оператором или за кодом хаба — это сознательное ограничение безопасности.

Интеграция в хаб
----------------
1) Как библиотека (рекомендуемый путь):

       from hub_optimizer_agent import HubOptimizer

       opt = HubOptimizer(telemetry=hub_telemetry, nodes=hub_nodes)
       report = opt.plan(task_class="code")      # полный отчёт
       route = opt.route("redteam")              # только маршрутизация
       anomalies = opt.detect_anomalies()        # только аномалии

   Форматы входа:
     telemetry — вывод blackfox_node_telemetry (ключи "ts", "nodes", "host");
     nodes     — список из вывода blackfox_list_nodes (список "nodes").

2) Как CLI (одноразово или из планировщика):

       python hub_optimizer_agent.py report  --input state.json
       python hub_optimizer_agent.py route   --input state.json --task-class code
       python hub_optimizer_agent.py plan    --input state.json --task-class review

   state.json — либо файл {"telemetry": {...}, "nodes": [...]}, либо чистая
   телеметрия, либо {"nodes": [...]} из blackfox_list_nodes.

3) Как шаг пайплайна оркестрации:

       echo '{"telemetry": ...}' | python hub_optimizer_agent.py plan \
            --input - --task-class analysis --format json

   Агент добавит рекомендации к состоянию кластера; следующий шаг пайплайна
   получает их через stdout.

4) Автономно (режим watch — непрерывное наблюдение и решения):

       python hub_optimizer_agent.py watch --input state.json \
           --interval 30 --journal optimizer.jsonl

    Каждый тик агент перечитывает состояние кластера и:
      - дедуплицирует аномалии (событие только при появлении,
        эскалации уровня или восстановлении);
      - строит тренды по окну истории (перегрев, рост занятой VRAM/ОЗУ,
        деградация задержки);
      - принимает решения: restart_llm (LLM офлайн), switch_model (модель
        не влезает в VRAM), notify (перегрев, офлайн-узлы, давление).
    Повторное решение по тому же узлу подавляется cooldown-тиками.
    Решения применяет исполнитель (executor): по умолчанию dry-run —
    решения фиксируются в журнале, но не выполняются. Для реального
    применения подключите адаптер к API хаба:

       python hub_optimizer_agent.py watch --input state.json \
           --executor myhub.actions:HubActions

    где HubActions.execute(decision) выполняет решение средствами хаба.
    С флагом --quiet спокойные тики (без событий, решений и трендов)
    не пишутся вовсе: журнал содержит только заметные события.

    Для тестирования/демо есть --input-dir (последовательность снапшотов
    *.json, по одному на тик, по кругу) и --max-ticks (0 = бесконечно).

Зависимости: только стандартная библиотека Python 3.9+.

Где запускать
-------------
Файл сохраняется как hub_optimizer_agent.py и запускается на машине,
где работает хаб (например DESKTOP-CP6QK7U): в PowerShell/CMD или в
терминале хаба («Терминал → Разработка»). В репозиторий хаба файл
попадает через dev-сессию: слияние изменений выполняет оператор.
Агент не устанавливается сам — его нужно скачать и положить на машину.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import glob
import itertools
import json
import os
import re
import signal
import sys
import time
from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional, Tuple

AGENT_NAME = "hub-optimizer"
AGENT_VERSION = "1.1.0"

# --------------------------------------------------------------------------
# Статические справочники и пороги (перекрываются через cfg в HubOptimizer)
# --------------------------------------------------------------------------

DEFAULT_CONFIG: Dict[str, Any] = {
    "latency_ref_ms": 200.0,     # задержка, выше которой баллы за скорость = 0
    "temp_warn_c": 80.0,         # перегрев GPU
    "temp_good_c": 60.0,         # ниже этой температуры — полный балл
    "gpu_mem_warn_pct": 90.0,    # давление на видеопамять
    "ram_warn_pct": 90.0,        # давление на ОЗУ
    "min_nodes_council": 3,      # минимум узлов для режима council
    "min_nodes_pipeline": 2,     # минимум узлов для режима pipeline
}

# Оценка следа модели в VRAM (ГБ) по подстрокам идентификатора модели.
# Порядок важен: первый совпавший ключ выигрывает.
MODEL_VRAM_GB: List[tuple] = [
    ("gpt-oss-20b", 13.0),          # MXFP4, MoE: ~12-13 ГБ
    ("27b", 16.5),                  # 27B Q4 ≈ 15-17 ГБ
    ("20b", 13.0),
    ("14b", 9.0),
    ("9b", 5.8),
    ("8b", 5.5),
    ("7b", 4.8),
    ("3b", 2.5),
]


def estimate_model_vram_gb(model_id: Optional[str]) -> Optional[float]:
    """Грубая оценка потребности модели в видеопамяти (ГБ) по её id."""
    if not model_id:
        return None
    mid = model_id.lower()
    for token, vram in MODEL_VRAM_GB:
        if token in mid:
            return vram
    m = re.search(r"(\d+(?:\.\d+)?)\s*b\b", mid)
    if m:  # эвристика: 0.55 байт/параметр ≈ Q4
        return round(float(m.group(1)) * 0.55, 1)
    return None


# Классы задач и их требования к узлам / рекомендуемые режимы.
#   requires — жёсткие требования (узел без них не допускается к задаче);
#   prefer   — мягкие бонусы при скоринге;
#   mode     — режим при одном доступном узле (расширяется при большем числе).
TASK_CLASSES: Dict[str, Dict[str, Any]] = {
    "chat": {
        "desc": "Обычный диалог, быстрые вопросы",
        "requires": [],
        "prefer": [],
        "mode": "single",
    },
    "code": {
        "desc": "Разработка и правки кода",
        "requires": [],
        "prefer": ["exec_enabled", "coder_model"],
        "mode": "single",
    },
    "redteam": {
        "desc": "Атаки/пентест, требуется исполнение команд на узле",
        "requires": ["exec_enabled"],
        "prefer": [],
        "mode": "single",
    },
    "vision": {
        "desc": "Работа с изображениями",
        "requires": ["vision"],
        "prefer": [],
        "mode": "single",
    },
    "review": {
        "desc": "Ревью/критика результата, консилиум",
        "requires": [],
        "prefer": [],
        "mode": "council",
    },
    "analysis": {
        "desc": "Глубокий анализ, многоэтапная работа",
        "requires": [],
        "prefer": [],
        "mode": "pipeline",
    },
}


# --------------------------------------------------------------------------
# Структуры результата
# --------------------------------------------------------------------------

@dataclass
class NodeScore:
    key: str
    name: str
    score: float = 0.0
    online: bool = False
    llm_online: bool = False
    reasons: List[str] = field(default_factory=list)
    warnings: List[str] = field(default_factory=list)


@dataclass
class Anomaly:
    level: str          # "info" | "warn" | "critical"
    node: str
    code: str
    message: str
    action: str

    def as_dict(self) -> Dict[str, str]:
        return {
            "level": self.level, "node": self.node, "code": self.code,
            "message": self.message, "action": self.action,
        }


@dataclass
class RouteDecision:
    task_class: str
    mode: str
    primary: Optional[str]
    fallback: Optional[str]
    candidates: List[str] = field(default_factory=list)
    reasons: List[str] = field(default_factory=list)
    warnings: List[str] = field(default_factory=list)


# --------------------------------------------------------------------------
# Вспомогательные функции безопасного доступа к данным наблюдения
# --------------------------------------------------------------------------

def _pct(x: Any) -> Optional[float]:
    """Число или None (None/строки/отсутствие не должны ронять агент)."""
    if isinstance(x, (int, float)) and not isinstance(x, bool):
        return float(x)
    return None


def _clamp(v: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return max(lo, min(hi, v))


class HubOptimizer:
    """Ядро агента: чистые функции над снапшотом состояния кластера."""

    def __init__(
        self,
        telemetry: Optional[Dict[str, Any]] = None,
        nodes: Optional[List[Dict[str, Any]]] = None,
        tasks: Optional[List[Dict[str, Any]]] = None,
        cfg: Optional[Dict[str, Any]] = None,
    ):
        self.telemetry = telemetry or {}
        self.nodes = nodes or []
        self.tasks = tasks or []
        self.cfg = dict(DEFAULT_CONFIG)
        if cfg:
            self.cfg.update(cfg)

        self._t_nodes: Dict[str, Dict[str, Any]] = {}
        raw = self.telemetry.get("nodes")
        if isinstance(raw, dict):
            self._t_nodes = {
                k: v for k, v in raw.items() if isinstance(v, dict)
            }
        self._n_nodes: Dict[str, Dict[str, Any]] = {
            n.get("key"): n for n in self.nodes
            if isinstance(n, dict) and n.get("key")
        }

    # ------------------------- доступ к узлам ----------------------------

    def _node(self, key: str) -> Dict[str, Any]:
        """Дескриптор узла (blackfox_list_nodes) + телеметрия одним словарём."""
        desc = self._n_nodes.get(key, {})
        tel = self._t_nodes.get(key, {})
        merged = dict(desc)
        merged["key"] = key
        merged.setdefault("name", tel.get("hostname") or key)
        merged["status"] = desc.get("status") or (
            "online" if tel.get("online") else "offline"
        )
        merged["telemetry"] = tel
        return merged

    def _all_keys(self) -> List[str]:
        keys = set(self._n_nodes) | set(self._t_nodes)
        return sorted(keys)

    def _is_online(self, node: Dict[str, Any]) -> bool:
        if node.get("status") == "online":
            return True
        return bool(node.get("telemetry", {}).get("online"))

    def _is_llm_online(self, node: Dict[str, Any]) -> bool:
        net = node.get("telemetry", {}).get("net", {}) or {}
        status = net.get("llm_status")
        if isinstance(status, str):
            return status.lower() in ("online", "ok", "ready", "idle")
        return self._is_online(node)  # нет данных — считаем по узлу

    def _gpus(self, node: Dict[str, Any]) -> List[Dict[str, Any]]:
        gpus = node.get("telemetry", {}).get("gpus")
        if isinstance(gpus, list):
            return [g for g in gpus if isinstance(g, dict)]
        return []

    def node_view(self, key: str) -> Dict[str, Any]:
        """Публичный объединённый вид узла (для PolicyEngine и интеграций)."""
        return self._node(key) if key in self._n_nodes or key in self._t_nodes else {}

    def all_keys(self) -> List[str]:
        """Публичный список ключей всех узлов (для автономного режима)."""
        return self._all_keys()

    # ------------------------- скоринг узлов -----------------------------

    def score_nodes(self) -> List[NodeScore]:
        """Интегральный скор 0..100 для каждого узла кластера.

        Веса: доступность 35, задержка 20, ресурсы 25, температуры 10,
        штраф за ошибки до 25.
        """
        scores: List[NodeScore] = []
        for key in self._all_keys():
            node = self._node(key)
            ns = NodeScore(key=key, name=node.get("name") or key)

            online = self._is_online(node)
            llm = self._is_llm_online(node)
            ns.online = online
            ns.llm_online = llm

            if not online:
                ns.score = 0.0
                err = node.get("telemetry", {}).get("has_error")
                ns.reasons.append(
                    "узел офлайн" + (" (флаг ошибки у агента узла)" if err else "")
                )
                scores.append(ns)
                continue

            # --- доступность (35) ---
            if llm:
                ns.score += 35.0
                ns.reasons.append("узел и LLM онлайн (+35)")
            else:
                ns.score += 10.0
                ns.warnings.append("узел онлайн, но LLM-сервер офлайн")

            # --- задержка (20) ---
            latency = _pct(
                (node.get("telemetry", {}).get("net", {}) or {}).get("llm_latency_ms")
            )
            if latency is None:
                latency = _pct(node.get("latency_ms"))
            if latency is not None:
                ref = self.cfg["latency_ref_ms"]
                pts = 20.0 * _clamp(1.0 - latency / ref)
                ns.score += pts
                ns.reasons.append(f"задержка {latency:.0f} мс (+{pts:.1f})")
            else:
                ns.score += 10.0  # нет данных — нейтрально

            # --- ресурсы (25): VRAM, загрузка GPU, ОЗУ ---
            pts = 0.0
            gpus = self._gpus(node)
            if gpus:
                gpu = gpus[0]
                mem_pct = _pct(gpu.get("mem_percent"))
                util = _pct(gpu.get("util_percent"))
                if mem_pct is not None:
                    free = _clamp(1.0 - mem_pct / 100.0)
                    pts += 12.0 * free
                    if mem_pct >= self.cfg["gpu_mem_warn_pct"]:
                        ns.warnings.append(
                            f"видеопамять загружена на {mem_pct:.0f}%"
                        )
                if util is not None:
                    pts += 8.0 * _clamp(1.0 - util / 100.0)
            ram_pct = _pct(node.get("telemetry", {}).get("ram", {}).get("percent"))
            if ram_pct is not None:
                pts += 5.0 * _clamp(1.0 - ram_pct / 100.0)
                if ram_pct >= self.cfg["ram_warn_pct"]:
                    ns.warnings.append(f"ОЗУ загружена на {ram_pct:.0f}%")
            ns.score += pts
            ns.reasons.append(f"ресурсы (+{pts:.1f})")

            # --- температуры (10) ---
            if gpus:
                temp = _pct(gpus[0].get("temp_c"))
                if temp is not None:
                    if temp <= self.cfg["temp_good_c"]:
                        ns.score += 10.0
                    elif temp < self.cfg["temp_warn_c"]:
                        span = self.cfg["temp_warn_c"] - self.cfg["temp_good_c"]
                        ns.score += 10.0 * _clamp(
                            1.0 - (temp - self.cfg["temp_good_c"]) / span
                        )
                    else:
                        ns.warnings.append(f"перегрев GPU {temp:.0f}°C")

            # --- штраф за ошибки ---
            if node.get("telemetry", {}).get("has_error"):
                ns.score = max(0.0, ns.score - 25.0)
                ns.warnings.append("агент узла сообщил об ошибке")

            ns.score = round(min(100.0, ns.score), 1)
            scores.append(ns)

        scores.sort(key=lambda s: s.score, reverse=True)
        return scores

    # ------------------------- аномалии -----------------------------------

    def detect_anomalies(self) -> List[Anomaly]:
        out: List[Anomaly] = []
        for key in self._all_keys():
            node = self._node(key)
            name = node.get("name") or key
            online = self._is_online(node)

            if not online:
                if node.get("enabled", True):
                    out.append(Anomaly(
                        "warn", key, "node_offline",
                        f"Включённый узел «{name}» офлайн",
                        "проверить машину и агент узла (agent_version, логи)",
                    ))
                continue

            if not self._is_llm_online(node):
                out.append(Anomaly(
                    "warn", key, "llm_offline",
                    f"Узел «{name}» онлайн, но LLM-сервер офлайн",
                    "перезапустить LLM-сервер узла / проверить модель",
                ))

            for gpu in self._gpus(node):
                idx = gpu.get("index", 0)
                temp = _pct(gpu.get("temp_c"))
                if temp is not None and temp >= self.cfg["temp_warn_c"]:
                    out.append(Anomaly(
                        "critical", key, f"gpu_overheat_{idx}",
                        f"GPU{idx} на «{name}»: {temp:.0f}°C",
                        "снизить нагрузку, проверить охлаждение",
                    ))
                mem_pct = _pct(gpu.get("mem_percent"))
                if mem_pct is not None and mem_pct >= self.cfg["gpu_mem_warn_pct"]:
                    out.append(Anomaly(
                        "warn", key, f"gpu_mem_pressure_{idx}",
                        f"GPU{idx} на «{name}»: видеопамять {mem_pct:.0f}%",
                        "проверить утечки/лишние процессы на GPU",
                    ))

            # Соответствие модели и VRAM узла.
            need = estimate_model_vram_gb(node.get("model"))
            gpus = self._gpus(node)
            hw = node.get("hardware") or ""
            if need is not None:
                if gpus:
                    total = _pct(gpus[0].get("mem_total_mb"))
                    if total is not None:
                        have = total / 1024.0
                        if need > have:
                            out.append(Anomaly(
                                "warn", key, "model_vram_mismatch",
                                f"Модель {node.get('model')} требует ~{need:.1f} ГБ, "
                                f"у «{name}» всего {have:.1f} ГБ VRAM",
                                "выбрать меньшую модель или узел с большей VRAM",
                            ))
                elif "rtx" not in hw.lower() and "nvidia" not in hw.lower():
                    # Для MLX/Metal узлов оценка VRAM неприменима — только инфо.
                    out.append(Anomaly(
                        "info", key, "model_size_check",
                        f"Модель {node.get('model')} (~{need:.1f} ГБ) на «{name}»: "
                        "проверить свободную унифицированную память вручную",
                        "проконтролировать объём свободной RAM при загрузке",
                    ))

            if node.get("telemetry", {}).get("has_error"):
                out.append(Anomaly(
                    "warn", key, "agent_error",
                    f"Агент узла «{name}» сообщил об ошибке",
                    "посмотреть логи агента узла",
                ))

        online_total = sum(1 for k in self._all_keys() if self._is_online(self._node(k)))
        if online_total == 0:
            out.append(Anomaly(
                "critical", "", "cluster_offline",
                "Нет ни одного онлайн-узла в кластере",
                "поднять хотя бы один узел перед постановкой задач",
            ))
        return out

    # ------------------------- маршрутизация и режимы ----------------------

    def healthy_nodes(self) -> List[str]:
        """Ключи узлов, пригодных к работе: онлайн и LLM доступна."""
        out = []
        for key in self._all_keys():
            node = self._node(key)
            if self._is_online(node) and self._is_llm_online(node):
                out.append(key)
        return out

    def recommend_mode(self, task_class: str) -> str:
        """Режим оркестрации под класс задачи и число здоровых узлов.

        council требует min_nodes_council здоровых узлов, pipeline —
        min_nodes_pipeline; иначе агент откатывается к single, чтобы
        не гонять консилиум на неполном составе.
        """
        spec = TASK_CLASSES.get(task_class, TASK_CLASSES["chat"])
        n = len(self.healthy_nodes())
        if n <= 1:
            return "single"
        if spec["mode"] == "council" and n < self.cfg["min_nodes_council"]:
            return "single"
        if spec["mode"] == "pipeline" and n < self.cfg["min_nodes_pipeline"]:
            return "single"
        return spec["mode"]

    def route(self, task_class: str) -> RouteDecision:
        spec = TASK_CLASSES.get(task_class, TASK_CLASSES["chat"])
        scores = {s.key: s for s in self.score_nodes()}
        decision = RouteDecision(
            task_class=task_class,
            mode=self.recommend_mode(task_class),
            primary=None,
            fallback=None,
        )

        ranked: List[tuple] = []
        for key in self._all_keys():
            node = self._node(key)
            sc = scores.get(key)
            if sc is None or sc.score <= 0:
                continue

            # Жёсткие требования класса задачи.
            ok = True
            if "exec_enabled" in spec["requires"] and not node.get("exec_enabled"):
                decision.warnings.append(
                    f"«{node.get('name')}» отклонён: exec_enabled=false"
                )
                ok = False
            if "vision" in spec["requires"] and not node.get("vision"):
                decision.warnings.append(
                    f"«{node.get('name')}» отклонён: нет vision"
                )
                ok = False
            if not ok:
                continue

            bonus = sc.score
            if "exec_enabled" in spec["prefer"] and node.get("exec_enabled"):
                bonus += 10
                decision.reasons.append(
                    f"«{node.get('name')}»: exec_enabled (+10)"
                )
            model = (node.get("model") or "").lower()
            if "coder_model" in spec["prefer"] and "coder" in model:
                bonus += 10
                decision.reasons.append(
                    f"«{node.get('name')}»: кодерская модель (+10)"
                )

            # Модель не влезает в VRAM — понижаем приоритет узла.
            need = estimate_model_vram_gb(node.get("model"))
            gpus = self._gpus(node)
            if need is not None and gpus and _pct(gpus[0].get("mem_total_mb")):
                have = _pct(gpus[0].get("mem_total_mb")) / 1024.0
                if need > have:
                    bonus -= 30
                    decision.warnings.append(
                        f"«{node.get('name')}»: модель ~{need:.1f} ГБ > VRAM "
                        f"{have:.1f} ГБ (−30)"
                    )

            ranked.append((bonus, key, node.get("name") or key))

        ranked.sort(key=lambda t: t[0], reverse=True)
        decision.candidates = [k for _, k, _ in ranked]
        if ranked:
            decision.primary = ranked[0][1]
            decision.reasons.insert(
                0, f"лучший узел: «{ranked[0][2]}» (скоринг {ranked[0][0]:.1f})"
            )
            if len(ranked) > 1:
                decision.fallback = ranked[1][1]
                decision.reasons.append(
                    f"резерв: «{ranked[1][2]}»"
                )
        else:
            decision.warnings.insert(
                0, "нет ни одного узла, удовлетворяющего требованиям задачи"
            )
        return decision

    # ------------------------- полный план --------------------------------

    def plan(self, task_class: Optional[str] = None) -> Dict[str, Any]:
        scores = self.score_nodes()
        anomalies = self.detect_anomalies()
        healthy = self.healthy_nodes()

        report: Dict[str, Any] = {
            "agent": AGENT_NAME,
            "version": AGENT_VERSION,
            "generated_at": _dt.datetime.now(_dt.timezone.utc).isoformat(),
            "cluster": {
                "nodes_total": len(self._all_keys()),
                "nodes_online": sum(1 for s in scores if s.online),
                "llm_online": len(healthy),
            },
            "scores": [
                {
                    "key": s.key, "name": s.name, "score": s.score,
                    "online": s.online, "llm_online": s.llm_online,
                    "reasons": s.reasons, "warnings": s.warnings,
                }
                for s in scores
            ],
            "anomalies": [a.as_dict() for a in anomalies],
            "summary": [],
        }

        if task_class:
            spec = TASK_CLASSES.get(task_class)
            if spec is None:
                report["routing"] = {
                    "error": f"неизвестный класс задачи: {task_class}",
                    "known": sorted(TASK_CLASSES),
                }
            else:
                rd = self.route(task_class)
                report["routing"] = {
                    "task_class": rd.task_class,
                    "task_desc": spec["desc"],
                    "mode": rd.mode,
                    "primary": rd.primary,
                    "fallback": rd.fallback,
                    "candidates": rd.candidates,
                    "reasons": rd.reasons,
                    "warnings": rd.warnings,
                }

        # Краткие рекомендации для человека.
        for a in anomalies:
            report["summary"].append(f"[{a.level}] {a.message} → {a.action}")
        if not healthy:
            report["summary"].insert(
                0, "КРИТИЧНО: в кластере нет работоспособных узлов с LLM."
            )
        return report


# --------------------------------------------------------------------------
# Автономный режим (watch): история, тренды, дедупликация, решения
# --------------------------------------------------------------------------

def _utcnow() -> str:
    return _dt.datetime.now(_dt.timezone.utc).isoformat()


def _gpu0(tel: Dict[str, Any]) -> Dict[str, Any]:
    gpus = tel.get("gpus") if isinstance(tel, dict) else None
    if isinstance(gpus, list) and gpus and isinstance(gpus[0], dict):
        return gpus[0]
    return {}


def _get_gpu_temp(tel: Dict[str, Any]) -> Optional[float]:
    return _pct(_gpu0(tel).get("temp_c"))


def _get_gpu_mem(tel: Dict[str, Any]) -> Optional[float]:
    return _pct(_gpu0(tel).get("mem_percent"))


def _get_latency(tel: Dict[str, Any]) -> Optional[float]:
    return _pct((tel.get("net") or {}).get("llm_latency_ms"))


def _get_ram_pct(tel: Dict[str, Any]) -> Optional[float]:
    return _pct((tel.get("ram") or {}).get("percent"))


def _get_cpu_pct(tel: Dict[str, Any]) -> Optional[float]:
    return _pct((tel.get("cpu") or {}).get("percent"))


# (имя_метрики, геттер, порог |дельты| за окно)
TREND_METRICS: List[tuple] = [
    ("gpu_temp_c", _get_gpu_temp, 5.0),       # °C
    ("gpu_mem_pct", _get_gpu_mem, 15.0),      # %
    ("llm_latency_ms", _get_latency, 50.0),   # мс
    ("ram_pct", _get_ram_pct, 15.0),          # %
    ("cpu_pct", _get_cpu_pct, 30.0),          # %
]


@dataclass
class Trend:
    node: str
    metric: str
    delta: float          # изменение за окно (плюс = деградация)
    points: int

    def as_dict(self) -> Dict[str, Any]:
        return {
            "node": self.node, "metric": self.metric,
            "delta": round(self.delta, 1), "points": self.points,
            "level": "warn" if self.delta > 0 else "info",
        }


class StateHistory:
    """Кольцевой буфер снапшотов состояния для анализа трендов."""

    def __init__(self, size: int = 16):
        self.size = max(2, int(size))
        self.samples: List[Dict[str, Any]] = []

    def push(self, telemetry: Dict[str, Any],
             nodes: List[Dict[str, Any]]) -> None:
        self.samples.append({
            "ts": _utcnow(),
            "telemetry": telemetry,
            "nodes": nodes,
        })
        if len(self.samples) > self.size:
            del self.samples[0]

    def trends(self, key: str) -> List[Trend]:
        """Тренды метрик узла key за накопленное окно (нужно >= 3 точек)."""
        out: List[Trend] = []
        for metric, getter, threshold in TREND_METRICS:
            series: List[float] = []
            for s in self.samples:
                tel = (s["telemetry"].get("nodes") or {}).get(key)
                if not isinstance(tel, dict):
                    continue
                v = getter(tel)
                if v is not None:
                    series.append(v)
            if len(series) >= 3:
                delta = series[-1] - series[0]
                if abs(delta) >= threshold:
                    out.append(Trend(key, metric, delta, len(series)))
        return out


class AnomalyTracker:
    """Дедупликация аномалий: событие только при появлении, эскалации
    уровня или восстановлении. Спокойные тики событий не порождают."""

    LEVEL_ORDER = {"info": 0, "warn": 1, "critical": 2}

    def __init__(self) -> None:
        self.active: Dict[Tuple[str, str], str] = {}

    def update(self, anomalies: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
        events: List[Dict[str, Any]] = []
        seen: set = set()
        for a in anomalies:
            k = (a.get("node") or "", a.get("code") or "")
            seen.add(k)
            prev = self.active.get(k)
            if prev is None:
                self.active[k] = a["level"]
                events.append({"event": "new", **a})
            elif self.LEVEL_ORDER.get(a["level"], 0) > self.LEVEL_ORDER.get(prev, 0):
                self.active[k] = a["level"]
                events.append({"event": "escalated", "from": prev, **a})
        for k in sorted(self.active):
            if k not in seen:
                del self.active[k]
                events.append({
                    "event": "recovered", "level": "info",
                    "node": k[0], "code": k[1],
                    "message": f"Аномалия {k[1]} на «{k[0] or 'кластер'}» устранена",
                    "action": "",
                })
        return events


@dataclass
class Decision:
    action: str          # "restart_llm" | "switch_model" | "notify"
    node: str
    args: Dict[str, Any]
    reason: str
    level: str

    def as_dict(self) -> Dict[str, Any]:
        return {
            "action": self.action, "node": self.node, "args": self.args,
            "reason": self.reason, "level": self.level,
        }


class PolicyEngine:
    """Автономные решения по правилам аномалий.

    Правила:
      llm_offline         -> restart_llm(node)
      model_vram_mismatch -> switch_model(node, suggested_max_gb)
      gpu_overheat_*      -> notify (critical)
      cluster_offline     -> notify (critical)
      node_offline /
      gpu_mem_pressure    -> notify (warn)
    Повтор одного и того же действия на том же узле подавляется
    cooldown-тиками (по умолчанию 3), чтобы агент не «молотил».
    """

    def __init__(self, cooldown_ticks: int = 3):
        self.cooldown = max(1, int(cooldown_ticks))
        self._last: Dict[Tuple[str, str], int] = {}

    def decide(self, opt: "HubOptimizer", report: Dict[str, Any],
               tick: int) -> List[Decision]:
        out: List[Decision] = []
        for a in report.get("anomalies", []):
            code = a.get("code") or ""
            node = a.get("node") or ""
            k = (code, node)
            if tick - self._last.get(k, -10 ** 9) < self.cooldown:
                continue
            decision: Optional[Decision] = None
            if code == "llm_offline":
                decision = Decision(
                    "restart_llm", node,
                    {"node": node}, a.get("message", ""), "warn",
                )
            elif code == "model_vram_mismatch":
                view = opt.node_view(node)
                args: Dict[str, Any] = {
                    "node": node, "current_model": view.get("model"),
                }
                gpus = view.get("telemetry", {}).get("gpus") or []
                if gpus and _pct(gpus[0].get("mem_total_mb")):
                    args["suggested_max_gb"] = round(
                        _pct(gpus[0]["mem_total_mb"]) / 1024.0 * 0.9, 1
                    )
                decision = Decision(
                    "switch_model", node, args,
                    a.get("message", ""), "warn",
                )
            elif code.startswith("gpu_overheat") or code == "cluster_offline":
                decision = Decision(
                    "notify", node, {"code": code},
                    f"{a.get('message', '')} → {a.get('action', '')}",
                    a.get("level", "warn"),
                )
            elif code in ("node_offline", "gpu_mem_pressure", "agent_error"):
                decision = Decision(
                    "notify", node, {"code": code},
                    f"{a.get('message', '')} → {a.get('action', '')}",
                    a.get("level", "warn"),
                )
            if decision is not None:
                self._last[k] = tick
                out.append(decision)
        return out


class DryRunExecutor:
    """Исполнитель по умолчанию: решения фиксируются, но не применяются.

    Для реального применения подключите свой класс через --executor
    module:Class. Контракт: execute(decision: Decision) -> dict с полями
    status/detail; close() для финализации (не обязателен).
    """

    name = "dry-run"

    def execute(self, decision: Decision) -> Dict[str, Any]:
        return {"status": "dry-run", "detail": "зафиксировано, не применено"}

    def close(self) -> None:
        pass


def _load_executor(spec: Optional[str]) -> DryRunExecutor:
    if not spec:
        return DryRunExecutor()
    module_name, _, cls_name = spec.partition(":")
    if not module_name or not cls_name:
        raise SystemExit("Ошибка: --executor ожидает формат 'модуль:Класс'")
    import importlib
    try:
        module = importlib.import_module(module_name)
        executor = getattr(module, cls_name)()
    except Exception as exc:  # noqa: BLE001 — оператору нужен понятный отказ
        raise SystemExit(f"Не удалось загрузить исполнитель {spec!r}: {exc}")
    if not hasattr(executor, "execute"):
        raise SystemExit(f"Исполнитель {spec!r} не реализует execute(decision)")
    return executor


def _emit(record: Dict[str, Any], fmt: str,
          journal: Optional[Any]) -> None:
    """Тик в stdout (компактно для text, целиком для json) и в журнал."""
    if fmt == "json":
        print(json.dumps(record, ensure_ascii=False))
    else:
        if record.get("kind") == "error":
            print(f"[ошибка] {record.get('message')}")
        elif record.get("kind") == "session":
            print(f"[старт] watch: интервал {record.get('interval')}с, "
                  f"исполнитель {record.get('executor')}")
        elif record.get("kind") == "session_end":
            print(f"[стоп] тиков {record.get('ticks')}, "
                  f"событий {record.get('events_total')}, "
                  f"решений {record.get('decisions_total')}")
        elif record.get("kind") == "tick":
            events = record.get("events") or []
            decisions = record.get("decisions") or []
            flags = []
            if events:
                kinds = [e["event"] for e in events]
                flags.append("события: " + ",".join(kinds))
            if decisions:
                flags.append("решения: " + ";".join(
                    f"{d['action']}({d['node']})[{d['result'].get('status')}]" 
                    if isinstance(d.get("result"), dict) else str(d)
                    for d in decisions
                ))
            if record.get("trends"):
                flags.append("тренды: " + ";".join(
                    f"{t['metric']}({t['node']}){t['delta']:+}"
                    for t in record["trends"]
                ))
            print(f"[тик {record['n']}] {record['ts'][:19]}Z "
                  f"онлайн {record.get('online', 0)}/"
                  f"{record.get('total', 0)} (LLM {record.get('llm_online', 0)})"
                  f" | {'; '.join(flags) if flags else 'спокойно'}")
    if journal is not None:
        journal.write(json.dumps(record, ensure_ascii=False) + "\n")
        journal.flush()


def cmd_watch(args: argparse.Namespace) -> int:
    """Цикл автономной работы: наблюдение, дедупликация, тренды, решения."""
    if args.input_dir:
        files = sorted(glob.glob(os.path.join(args.input_dir, "*.json")))
        if not files:
            print(f"Ошибка: в {args.input_dir} нет *.json", file=sys.stderr)
            return 2
        source_iter = itertools.cycle(files)
    elif args.input and args.input != "-":
        source_iter = itertools.repeat(args.input)
    else:
        print("Ошибка: watch требует --input файл или --input-dir каталог",
              file=sys.stderr)
        return 2

    journal = (open(args.journal, "a", encoding="utf-8")
               if args.journal and args.journal != "-" else None)
    executor = _load_executor(args.executor)
    history = StateHistory(size=args.history_size)
    tracker = AnomalyTracker()
    policy = PolicyEngine(cooldown_ticks=args.cooldown_ticks)

    running = {"flag": True}

    def _stop(signum: Any, frame: Any) -> None:
        running["flag"] = False

    for sig in (signal.SIGINT, getattr(signal, "SIGTERM", signal.SIGINT)):
        try:
            signal.signal(sig, _stop)
        except (ValueError, OSError):
            pass

    tick = 0
    stats = {"events": 0, "decisions": 0}
    _emit({"kind": "session", "ts": _utcnow(), "interval": args.interval,
           "executor": executor.name, "pid": os.getpid(),
           "task_class": args.task_class},
          args.format, journal)
    try:
        while running["flag"] and (args.max_ticks <= 0 or tick < args.max_ticks):
            tick += 1
            path = next(source_iter)
            try:
                data = _read_input(path)
            except Exception as exc:  # noqa: BLE001 — автономность: пережить битый тик
                _emit({"kind": "error", "ts": _utcnow(), "n": tick,
                       "message": f"не удалось прочитать {path}: {exc}"},
                      args.format, journal)
                if not _sleep(args.interval, running):
                    break
                continue

            state = _load_state(data)
            opt = HubOptimizer(telemetry=state["telemetry"],
                               nodes=state["nodes"], tasks=state["tasks"])
            report = opt.plan(task_class=args.task_class)
            history.push(state["telemetry"], state["nodes"])

            events = tracker.update(report["anomalies"])
            trends: List[Dict[str, Any]] = []
            for key in opt.healthy_nodes():
                trends.extend(t.as_dict() for t in history.trends(key))

            decisions: List[Dict[str, Any]] = []
            for d in policy.decide(opt, report, tick):
                result = executor.execute(d)
                decisions.append({**d.as_dict(), "result": result})
                stats["decisions"] += 1
            stats["events"] += len(events)

            quiet = not events and not decisions and not trends
            if args.quiet and quiet:
                continue  # спокойный тик: без записи в stdout и журнал

            _emit({
                "kind": "tick", "ts": _utcnow(), "n": tick,
                "source": path,
                "online": report["cluster"]["nodes_online"],
                "total": report["cluster"]["nodes_total"],
                "llm_online": report["cluster"]["llm_online"],
                "events": events,
                "trends": trends,
                "decisions": decisions,
                "scores": [
                    {"key": s["key"], "score": s["score"],
                     "llm_online": s["llm_online"]}
                    for s in report["scores"]
                ],
            }, args.format, journal)

            if not _sleep(args.interval, running):
                break
    finally:
        _emit({"kind": "session_end", "ts": _utcnow(), "ticks": tick,
               "events_total": stats["events"],
               "decisions_total": stats["decisions"],
               "active_anomalies": [
                   {"node": k[0], "code": k[1], "level": v}
                   for k, v in sorted(tracker.active.items())
               ]},
              args.format, journal)
        executor.close()
        if journal is not None:
            journal.close()
    return 0


def _sleep(interval: float, running: Dict[str, bool]) -> bool:
    """Прерываемый сон: False, если получен сигнал остановки."""
    left = max(0.0, float(interval))
    while left > 0 and running["flag"]:
        step = min(0.5, left)
        time.sleep(step)
        left -= step
    return running["flag"]


# --------------------------------------------------------------------------
# Текстовое резюме (для вывода в чат хаба)
# --------------------------------------------------------------------------

def render_text(report: Dict[str, Any]) -> str:
    lines: List[str] = []
    c = report["cluster"]
    lines.append(
        f"Отчёт {report['agent']} v{report['version']} "
        f"({report['generated_at'][:19]}Z)"
    )
    lines.append(
        f"Узлы: всего {c['nodes_total']}, онлайн {c['nodes_online']}, "
        f"с LLM {c['llm_online']}"
    )
    lines.append("")
    lines.append("Скоринг узлов:")
    for s in report["scores"]:
        mark = "✅" if s["llm_online"] else ("🟡" if s["online"] else "🔴")
        lines.append(
            f"  {mark} {s['name']} ({s['key']}): {s['score']:.1f}/100"
        )
        for w in s["warnings"]:
            lines.append(f"      ⚠ {w}")
    lines.append("")
    if report.get("anomalies"):
        lines.append("Аномалии:")
        for a in report["anomalies"]:
            lines.append(f"  [{a['level']}] {a['node'] or 'кластер'}: {a['message']}")
            lines.append(f"      → {a['action']}")
        lines.append("")
    if "routing" in report:
        r = report["routing"]
        if "error" in r:
            lines.append(f"Маршрутизация: {r['error']}")
        else:
            lines.append(f"Задача «{r['task_class']}»: {r['task_desc']}")
            lines.append(
                f"Режим: {r['mode']}; основной узел: {r['primary'] or '—'}; "
                f"резерв: {r['fallback'] or '—'}"
            )
            for w in r["warnings"]:
                lines.append(f"  ⚠ {w}")
        lines.append("")
    if report["summary"]:
        lines.append("Рекомендации:")
        for s in report["summary"]:
            lines.append(f"  • {s}")
    return "\n".join(lines)


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------

def _load_state(data: Dict[str, Any]) -> Dict[str, Any]:
    """Разбирает входной JSON: объединённый, чистая телеметрия или список узлов."""
    telemetry: Dict[str, Any] = {}
    nodes: List[Dict[str, Any]] = []
    tasks: List[Dict[str, Any]] = []

    if "telemetry" in data and isinstance(data["telemetry"], dict):
        telemetry = data["telemetry"]
    elif "ts" in data or "host" in data or (
        isinstance(data.get("nodes"), dict)
    ):
        telemetry = data  # чистый вывод blackfox_node_telemetry

    if isinstance(data.get("nodes"), list):
        nodes = data["nodes"]  # чистый вывод blackfox_list_nodes
    if isinstance(data.get("tasks"), list):
        tasks = data["tasks"]
    if isinstance(telemetry.get("tasks"), list):
        tasks = telemetry["tasks"]

    return {"telemetry": telemetry, "nodes": nodes, "tasks": tasks}


def _read_input(path: str) -> Dict[str, Any]:
    if path == "-":
        raw = sys.stdin.read()
    else:
        with open(path, "r", encoding="utf-8") as fh:
            raw = fh.read()
    data = json.loads(raw)
    if not isinstance(data, dict):
        raise SystemExit("Ошибка: входной JSON должен быть объектом")
    return data


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="hub_optimizer_agent",
        description="Агент-оптимизатор BlackFox AI Workstation: скоринг узлов, "
                    "маршрутизация задач, выбор режима оркестрации, аномалии.",
    )
    p.add_argument(
        "command", choices=["report", "route", "plan", "watch"],
        help="report — только состояние; route — только маршрутизация; "
             "plan — полный отчёт с маршрутизацией; "
             "watch — автономный режим (наблюдение и решения)",
    )
    p.add_argument(
        "--input", default="-",
        help="путь к JSON-файлу состояния или '-' для stdin",
    )
    p.add_argument(
        "--task-class", default=None,
        choices=sorted(TASK_CLASSES),
        help="класс задачи для route/plan",
    )
    p.add_argument(
        "--format", choices=["json", "text"], default="text",
        help="формат вывода (по умолчанию text)",
    )
    w = p.add_argument_group("watch (автономный режим)")
    w.add_argument(
        "--interval", type=float, default=30.0,
        help="секунды между тиками наблюдения (по умолчанию 30)",
    )
    w.add_argument(
        "--max-ticks", type=int, default=0,
        help="остановиться после N тиков (0 = бесконечно, до SIGINT/SIGTERM)",
    )
    w.add_argument(
        "--journal", default=None,
        help="файл журнала JSONL (дописывается; '-' отключает журнал)",
    )
    w.add_argument(
        "--history-size", type=int, default=16,
        help="глубина окна истории для трендов, тиков (по умолчанию 16)",
    )
    w.add_argument(
        "--cooldown-ticks", type=int, default=3,
        help="минимум тиков между повторами одного решения на узле",
    )
    w.add_argument(
        "--executor", default=None,
        help="исполнитель решений 'модуль:Класс' (по умолчанию dry-run)",
    )
    w.add_argument(
        "--input-dir", default=None,
        help="каталог со снапшотами *.json: по одному на тик, по кругу",
    )
    w.add_argument(
        "--quiet", action="store_true",
        help="не выводить спокойные тики (без событий, решений и трендов)",
    )
    return p


def main(argv: Optional[List[str]] = None) -> int:
    args = build_arg_parser().parse_args(argv)

    if args.command in ("route", "plan") and not args.task_class:
        print(
            "Ошибка: для route/plan укажите --task-class "
            f"(один из: {', '.join(sorted(TASK_CLASSES))})",
            file=sys.stderr,
        )
        return 2

    if args.command == "watch":
        return cmd_watch(args)

    data = _read_input(args.input)
    state = _load_state(data)
    opt = HubOptimizer(
        telemetry=state["telemetry"],
        nodes=state["nodes"],
        tasks=state["tasks"],
    )

    if args.command == "route":
        report = opt.plan(task_class=args.task_class)
        routing = report.get("routing", {})
        out: Dict[str, Any] = {"routing": routing, "anomalies": report["anomalies"]}
        print(json.dumps(out, ensure_ascii=False, indent=2) if args.format == "json"
              else render_text({"agent": AGENT_NAME, "version": AGENT_VERSION,
                                "generated_at": report["generated_at"],
                                "cluster": report["cluster"],
                                "scores": [], "anomalies": report["anomalies"],
                                "routing": routing, "summary": []}))
        return 0

    report = opt.plan(task_class=args.task_class)
    print(json.dumps(report, ensure_ascii=False, indent=2)
          if args.format == "json" else render_text(report))
    return 0


if __name__ == "__main__":
    sys.exit(main())