"""Тесты общего плана гибридного конвейера (common_plan) и сопоставления этапов с предыдущим узлом."""
import os
import sys
import threading
from pathlib import Path
import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

os.environ.setdefault("BLACKFOX_DATA", str(ROOT / "tests" / "_tmpdata"))

import hub_server  # noqa: E402
from hub_server import normalize_plan, plan_for, TaskRunner, config, threads  # noqa: E402


def test_normalize_plan_common_plan_preservation():
    # 1. Normal dictionary with stages and common_plan
    p = {
        "common_plan": "  1. Сбор данных  2. Обработка  3. Итог  ",
        "stages": [
            {"name": "Этап 1", "nodes": ["pc_primary"], "instruction": "Собери данные", "context": "all"},
            {"name": "Этап 2", "nodes": ["pc_primary"], "instruction": "Сформируй итог", "context": "last"}
        ]
    }
    norm = normalize_plan(p)
    assert norm["common_plan"] == "1. Сбор данных  2. Обработка  3. Итог"
    assert len(norm["stages"]) == 2
    assert norm["stages"][0]["context"] == "all"
    assert norm["stages"][1]["context"] == "last"

    # 2. Aliases overall_plan and general_plan
    p2 = {"overall_plan": "Глобальная стратегия", "stages": [{"name": "Шаг", "nodes": ["pc_primary"]}]}
    assert normalize_plan(p2)["common_plan"] == "Глобальная стратегия"

    p3 = {"general_plan": "Общая цель", "stages": [{"name": "Шаг", "nodes": ["pc_primary"]}]}
    assert normalize_plan(p3)["common_plan"] == "Общая цель"

    # 3. None or missing common_plan
    p4 = {"stages": [{"name": "Шаг", "nodes": ["pc_primary"]}]}
    assert normalize_plan(p4)["common_plan"] == ""

    # 4. Empty or invalid plan
    assert normalize_plan(None)["common_plan"] == ""
    assert normalize_plan({})["common_plan"] == ""


def test_plan_for_modes():
    t = {"id": "t1", "plan": {"common_plan": "План кластера", "stages": [{"name": "С1", "nodes": ["pc_primary"]}]}}
    
    # Hybrid mode uses thread's plan
    hp = plan_for("hybrid", "pc_primary", t)
    assert hp["common_plan"] == "План кластера"
    assert len(hp["stages"]) == 1

    # Single mode
    sp = plan_for("single", "pc_primary", t)
    assert sp["common_plan"] == ""
    assert len(sp["stages"]) == 1

    # All mode
    ap = plan_for("all", "pc_primary", t)
    assert ap["common_plan"] == ""


def test_worker_hybrid_common_plan_and_last_node_correlation(monkeypatch):
    """Проверяем, что _worker передаёт общий план на этапе 0, а на этапе с контекстом 'last'

    включает результаты предшествующего узла и явное указание на сопоставление общего плана и предшествующего узла.
    """
    runner = TaskRunner()
    captured_messages = []

    def mock_query_llm(node_key, messages, llm_opts, on_progress=None, cancel_event=None):
        captured_messages.append({"node": node_key, "messages": list(messages)})
        # имитируем возврат ответа модели
        stage_num = len(captured_messages)
        return {
            "content": f"Ответ этапа {stage_num} от узла {node_key}",
            "tokens": 42,
            "latency_ms": 100,
            "model": "test-model"
        }

    monkeypatch.setattr(hub_server, "query_llm", mock_query_llm)

    # Создаём временный тред
    tid = threads.create("Test Hybrid Thread", owner_id="u1", owner_name="Admin")["id"]

    plan = {
        "common_plan": "1. Первичный анализ\n2. Детальная проработка\n3. Финальный отчёт",
        "stages": [
            {
                "name": "Анализ",
                "nodes": [{"key": "pc_primary", "instruction": "Выдели ключевые тезисы"}],
                "instruction": "",
                "context": "none"
            },
            {
                "name": "Проработка",
                "nodes": [{"key": "pc_primary", "instruction": "Углуби тезисы"}],
                "instruction": "",
                "context": "last"  # контекст: предыдущий узел
            }
        ]
    }

    cancel_ev = threading.Event()
    legacy = {}
    llm_opts = {"history_turns": 8, "pipeline_context_chars": 1500}

    runner._worker(
        task_id=9999,
        thread_id=tid,
        plan=plan,
        prompt="Как оптимизировать распределённый кластер?",
        llm_opts=llm_opts,
        skill={"id": "default", "params": {}},
        no_roles=False,
        cancel_ev=cancel_ev,
        legacy=legacy
    )

    assert len(captured_messages) == 2

    # --- Проверка Этапа 1 (si == 0)
    stage1_msgs = captured_messages[0]["messages"]
    stage1_user_text = stage1_msgs[-1]["content"]

    assert "=== ОБЩИЙ ПЛАН ГИБРИДА ===" in stage1_user_text
    assert "1. Первичный анализ\n2. Детальная проработка\n3. Финальный отчёт" in stage1_user_text
    assert "=== ЗАДАЧА ПОЛЬЗОВАТЕЛЯ ===" in stage1_user_text
    assert "Как оптимизировать распределённый кластер?" in stage1_user_text
    assert "=== УКАЗАНИЕ К ОБЩЕМУ ПЛАНУ ===" in stage1_user_text
    assert "начальный этап общего плана" in stage1_user_text

    # --- Проверка Этапа 2 (si == 1, context: "last")
    stage2_msgs = captured_messages[1]["messages"]
    stage2_user_text = stage2_msgs[-1]["content"]

    assert "=== ОБЩИЙ ПЛАН ГИБРИДА ===" in stage2_user_text
    assert "=== РЕЗУЛЬТАТЫ ПРЕДШЕСТВУЮЩЕГО УЗЛА (ЭТАПА) ===" in stage2_user_text
    assert "Ответ этапа 1 от узла pc_primary" in stage2_user_text
    assert "=== СОПОСТАВЛЕНИЕ С ОБЩИМ ПЛАНОМ ===" in stage2_user_text
    assert "Сопоставь общий план гибрида и результаты предшествующего узла" in stage2_user_text


def test_worker_hybrid_without_common_plan(monkeypatch):
    """Проверяем обратную совместимость: если общего плана нет, заголовков общего плана нет."""
    runner = TaskRunner()
    captured_messages = []

    def mock_query_llm(node_key, messages, llm_opts, on_progress=None, cancel_event=None):
        captured_messages.append({"node": node_key, "messages": list(messages)})
        return {"content": "Ответ", "tokens": 10, "latency_ms": 50, "model": "test-model"}

    monkeypatch.setattr(hub_server, "query_llm", mock_query_llm)

    tid = threads.create("Test Thread 2", owner_id="u1")["id"]
    plan = {
        "stages": [
            {"name": "Шаг 1", "nodes": [{"key": "pc_primary"}], "context": "none"},
            {"name": "Шаг 2", "nodes": [{"key": "pc_primary"}], "context": "last"}
        ]
    }

    runner._worker(
        task_id=9998,
        thread_id=tid,
        plan=plan,
        prompt="Обычный запрос",
        llm_opts={},
        skill={"id": "default"},
        no_roles=False,
        cancel_ev=threading.Event(),
        legacy={}
    )

    assert len(captured_messages) == 2
    # Общий план не задан, поэтому заголовков общего плана быть не должно
    assert "=== ОБЩИЙ ПЛАН ГИБРИДА ===" not in captured_messages[0]["messages"][-1]["content"]
    assert "=== ОБЩИЙ ПЛАН ГИБРИДА ===" not in captured_messages[1]["messages"][-1]["content"]
    assert "=== СОПОСТАВЛЕНИЕ С ОБЩИМ ПЛАНОМ ===" not in captured_messages[1]["messages"][-1]["content"]
    # Но результаты предыдущих этапов присутствуют
    assert "=== РЕЗУЛЬТАТЫ ПРЕДШЕСТВУЮЩЕГО УЗЛА (ЭТАПА) ===" in captured_messages[1]["messages"][-1]["content"]


def test_worker_hybrid_context_all_and_none(monkeypatch):
    """Проверяем поведение context='all' и context='none' при наличии общего плана."""
    runner = TaskRunner()
    captured_messages = []

    def mock_query_llm(node_key, messages, llm_opts, on_progress=None, cancel_event=None):
        captured_messages.append({"node": node_key, "messages": list(messages)})
        return {"content": f"Результат этапа {len(captured_messages)}", "tokens": 15, "latency_ms": 30, "model": "test-model"}

    monkeypatch.setattr(hub_server, "query_llm", mock_query_llm)

    tid = threads.create("Test Context Modes", owner_id="u1")["id"]
    plan = {
        "common_plan": "Сквозной глобальный план",
        "stages": [
            {"name": "Шаг 1", "nodes": [{"key": "pc_primary"}], "context": "none"},
            {"name": "Шаг 2 (изолированный)", "nodes": [{"key": "pc_primary"}], "context": "none"},
            {"name": "Шаг 3 (все этапы)", "nodes": [{"key": "pc_primary"}], "context": "all"}
        ]
    }

    runner._worker(
        task_id=9997,
        thread_id=tid,
        plan=plan,
        prompt="Комплексный вопрос",
        llm_opts={},
        skill={"id": "default"},
        no_roles=False,
        cancel_ev=threading.Event(),
        legacy={}
    )

    assert len(captured_messages) == 3

    # Шаг 2 (context: none)
    msg2 = captured_messages[1]["messages"][-1]["content"]
    assert "=== ОБЩИЙ ПЛАН ГИБРИДА ===" in msg2
    assert "Данный этап выполняется изолированно" in msg2
    assert "РЕЗУЛЬТАТЫ" not in msg2

    # Шаг 3 (context: all)
    msg3 = captured_messages[2]["messages"][-1]["content"]
    assert "=== ОБЩИЙ ПЛАН ГИБРИДА ===" in msg3
    assert "=== РЕЗУЛЬТАТЫ ПРЕДЫДУЩИХ ЭТАПОВ ===" in msg3
    assert "Результат этапа 1" in msg3
    assert "Результат этапа 2" in msg3
    assert "=== СОПОСТАВЛЕНИЕ С ОБЩИМ ПЛАНОМ ===" in msg3
    assert "Сопоставь общий план гибрида и результаты предшествующих этапов" in msg3


def test_thread_meta_plan_common_plan_persistence():
    """Проверяем сохранение плана с common_plan в метаданные треда."""
    tid = threads.create("Test Persistence", owner_id="u1")["id"]
    plan = {
        "common_plan": "План для сохранения",
        "stages": [{"name": "Этап 1", "nodes": [{"key": "pc_primary"}], "context": "last"}]
    }
    threads.set_meta(tid, plan=normalize_plan(plan))

    t = threads.get(tid)
    assert t["plan"]["common_plan"] == "План для сохранения"
    assert len(t["plan"]["stages"]) == 1
    assert t["plan"]["stages"][0]["context"] == "last"


def test_normalize_plan_preserves_empty_stages_when_not_required():
    """Проверяем, что добавленные этапы без узлов (nodes=[]) не слетают при нормализации метаданных."""
    plan_with_empty_stage = {
        "common_plan": "План",
        "stages": [
            {"name": "Этап 1", "nodes": ["pc_primary"], "instruction": "Шаг 1"},
            {"name": "Этап 2 (новый)", "nodes": [], "instruction": ""},
        ]
    }
    # Для сохранения черновика / метаданных require_nodes=False по умолчанию
    norm_draft = normalize_plan(plan_with_empty_stage, require_nodes=False)
    assert len(norm_draft["stages"]) == 2
    assert norm_draft["stages"][0]["name"] == "Этап 1"
    assert norm_draft["stages"][1]["name"] == "Этап 2 (новый)"
    assert norm_draft["stages"][1]["nodes"] == []

    # Для запуска раннером require_nodes=True фильтрует пустые этапы
    norm_run = normalize_plan(plan_with_empty_stage, require_nodes=True)
    assert len(norm_run["stages"]) == 1
    assert norm_run["stages"][0]["name"] == "Этап 1"


def test_threads_create_with_plan_and_summaries_persistence():
    """Проверяем, что threads.create принимает plan, а summaries() возвращает plan для списка тредов."""
    initial_plan = {
        "common_plan": "Конвейерная задача",
        "stages": [
            {"name": "Этап 1", "nodes": ["pc_primary"]},
            {"name": "Этап 2 (пустой)", "nodes": []}
        ]
    }
    created = threads.create(
        "Гибридный чат 1",
        mode="hybrid",
        owner_id="u1",
        owner_name="User",
        plan=initial_plan
    )
    tid = created["id"]
    assert created["plan"] is not None
    assert len(created["plan"]["stages"]) == 2

    # Проверяем, что тред в хранилище сохранил оба этапа
    stored = threads.get(tid)
    assert stored["plan"] is not None
    assert len(stored["plan"]["stages"]) == 2
    assert stored["plan"]["stages"][1]["name"] == "Этап 2 (пустой)"

    # Проверяем summaries() — список, отдаваемый в State.threads
    sums = threads.summaries()
    summary = next((s for s in sums if s["id"] == tid), None)
    assert summary is not None
    assert "plan" in summary
    assert summary["plan"] is not None
    assert len(summary["plan"]["stages"]) == 2

