"""Проверенные шаблоны задач (ADR §3: сначала библиотека шаблонов, затем ограниченное планирование).

kv_fit — учебная задача ADR §14: уложится ли модель в бюджет памяти.
    S1  LLM       вывести выражение KV (какие величины перемножать)      program:kv_expression
    C1  программа вычислить выражение — ограниченный калькулятор       program:kv_cache_bytes
    S2  программа сравнить веса + KV + прочие с бюджетом                program:budget_fit
    I1  LLM       сформулировать вывод с оговорками                     independent-check (другая модель)
Числа в ответе берутся из артефактов C1/S2, а не генерируются заново.
"""

GIB = 2 ** 30

KV_INPUT = {"layers": 32, "kv_heads": 8, "query_heads": 32, "head_dim": 128, "context": 4096, "batch": 1,
            "bytes_per_elem": 2, "weights_bytes": 5 * GIB, "other_bytes": 1 * GIB, "budget_bytes": 8 * GIB}

LLM_OPERATIONS = ("kv_expression", "compose")
PROGRAM_OPERATIONS = ("calc_product", "calc_budget")


def kv_fit(llm_tokens=8000, llm_timeout_s=300):
    lim = {"max_output_tokens": llm_tokens, "timeout_s": llm_timeout_s}
    calc = {"max_output_tokens": 1, "timeout_s": 10}
    return [
        {"task_id": "S1", "operation": "kv_expression", "output_type": "KVExpression", "input_refs": ["P1"],
         "requirement_ids": ["req-memory"], "acceptance_policy": "program:kv_expression", "limits": dict(lim),
         "instruction": "Составь выражение размера KV-кэша в байтах как произведение множителей. Множитель — имя поля "
                        "из входа P1 или целая константа. Учти K и V (множитель 2), используй KV-головы, а не "
                        "query-головы, учти batch и размер элемента в байтах. Ничего не вычисляй. "
                        "payload: {\"factors\": [множители]}."},
        {"task_id": "C1", "operation": "calc_product", "output_type": "KVEstimate", "input_refs": ["P1"],
         "depends_on": ["S1"], "requirement_ids": ["req-memory"], "acceptance_policy": "program:kv_cache_bytes",
         "limits": dict(calc), "instruction": "Вычислить произведение принятых множителей по входу P1."},
        {"task_id": "S2", "operation": "calc_budget", "output_type": "BudgetFit", "input_refs": ["P1"],
         "depends_on": ["C1"], "requirement_ids": ["req-budget"], "acceptance_policy": "program:budget_fit",
         "limits": dict(calc), "instruction": "Сложить weights_bytes, kv_bytes и other_bytes; сравнить с budget_bytes."},
        {"task_id": "I1", "operation": "compose", "output_type": "Text", "depends_on": ["S2"],
         "requirement_ids": ["req-memory", "req-budget"], "limits": dict(lim),
         "instruction": "Кратко (2–4 предложения, по-русски) сформулируй для пользователя, укладывается ли модель в "
                        "бюджет памяти, с числами в GiB (1 GiB = 1073741824 байт). Числа бери только из входов, не "
                        "пересчитывай. Обязательно оговорка: это расчёт по упрощённой модели памяти, реальный запуск "
                        "на GPU не проверялся. payload: {\"text\": строка}."},
    ]
