//! Проверенные шаблоны задач (cognitive/templates.py; ADR §3, §14).
//!
//! kv_fit — уложится ли модель в бюджет памяти: S1 (LLM, выражение KV, program:kv_expression) → C1 (программа,
//! произведение) → S2 (программа, бюджет) → I1 (LLM, вывод с оговорками, независимая проверка другой моделью).

use serde_json::{json, Map, Value};

pub const GIB: i64 = 1 << 30;
pub const LLM_OPERATIONS: [&str; 2] = ["kv_expression", "compose"];

pub fn kv_input() -> Map<String, Value> {
    json!({"layers": 32, "kv_heads": 8, "query_heads": 32, "head_dim": 128, "context": 4096, "batch": 1,
           "bytes_per_elem": 2, "weights_bytes": 5 * GIB, "other_bytes": GIB, "budget_bytes": 8 * GIB})
    .as_object()
    .unwrap()
    .clone()
}

pub fn kv_fit(llm_tokens: i64, llm_timeout_s: i64) -> Vec<Value> {
    let lim = json!({"max_output_tokens": llm_tokens, "timeout_s": llm_timeout_s});
    let calc = json!({"max_output_tokens": 1, "timeout_s": 10});
    vec![
        json!({"task_id": "S1", "operation": "kv_expression", "output_type": "KVExpression", "input_refs": ["P1"],
               "requirement_ids": ["req-memory"], "acceptance_policy": "program:kv_expression", "limits": lim,
               "instruction": "Составь выражение размера KV-кэша в байтах как произведение множителей. Множитель — имя поля из входа P1 или целая константа. Учти K и V (множитель 2), используй KV-головы, а не query-головы, учти batch и размер элемента в байтах. Ничего не вычисляй. payload: {\"factors\": [множители]}."}),
        json!({"task_id": "C1", "operation": "calc_product", "output_type": "KVEstimate", "input_refs": ["P1"],
               "depends_on": ["S1"], "requirement_ids": ["req-memory"], "acceptance_policy": "program:kv_cache_bytes",
               "limits": calc, "instruction": "Вычислить произведение принятых множителей по входу P1."}),
        json!({"task_id": "S2", "operation": "calc_budget", "output_type": "BudgetFit", "input_refs": ["P1"],
               "depends_on": ["C1"], "requirement_ids": ["req-budget"], "acceptance_policy": "program:budget_fit",
               "limits": calc, "instruction": "Сложить weights_bytes, kv_bytes и other_bytes; сравнить с budget_bytes."}),
        json!({"task_id": "I1", "operation": "compose", "output_type": "Text", "depends_on": ["S2"],
               "requirement_ids": ["req-memory", "req-budget"], "limits": lim,
               "instruction": "Кратко (2–4 предложения, по-русски) сформулируй для пользователя, укладывается ли модель в бюджет памяти, с числами в GiB (1 GiB = 1073741824 байт). Числа бери только из входов, не пересчитывай. Обязательно оговорка: это расчёт по упрощённой модели памяти, реальный запуск на GPU не проверялся. payload: {\"text\": строка}."}),
    ]
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_text_as_python() {
        // контрольная сумма текстов шаблона, посчитанная по cognitive/templates.py
        let t = super::kv_fit(8000, 300);
        let all: String = t
            .iter()
            .map(|x| x["instruction"].as_str().unwrap())
            .collect();
        assert_eq!(
            &super::super::contracts::sha256_hex(all.as_bytes())[..12],
            "6d89a54d188c"
        );
    }
}
