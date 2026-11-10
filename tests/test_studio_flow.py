"""Свой режим работы моделей: ветки, круги, обратные связи, настройки нейрона, библиотека режимов."""
import json
import threading

import pytest

import studio_core as core
from test_studio import ADMIN, SUPER, act, answers, called, done, items, lab, new_chat, rt, seat, send, wait      # noqa: F401 (lab — фикстура)


def branch(bid, **fields):
    return dict({"id": bid, "name": bid.upper(), "rounds": 1, "carry": "all", "stop": "", "note": ""}, **fields)


def flow_chat(lab, seats, links=(), loops=(), branches=(), run="together", mode="chat"):
    rows = [s if isinstance(s, dict) else seat(s) for s in seats]
    chat = new_chat(lab, [dict(r, branch="") for r in rows], mode=mode)
    return act(lab, "chat_update", id=chat["id"], participants=rows, links=list(links), loops=list(loops), branches=list(branches), run=run)["chat"]


def calls_of(lab, node):
    return [c[1] for c in lab.calls if c[0] == node]


def prompt(messages):
    return messages[-1]["content"]


# ---- старые чаты ---------------------------------------------------------------------------------------------------
def test_chat_without_flow_fields_runs_exactly_as_before(lab):
    chat = new_chat(lab, ["a", "b"], [["a", "b"]])
    assert "branches" not in chat or not chat["branches"]
    send(lab, chat, "x")
    rows = done(lab, chat)
    assert [c[0] for c in lab.calls] == ["a", "b"] and "branch" not in json.dumps(rows) and "round" not in json.dumps([r for r in rows if r["kind"] == "text"])


def test_old_seat_fields_stay_minimal():
    seats, _ = core.clean_graph([seat("a")], [], lambda e: True)
    assert not {"branch", "when", "sees"} & set(seats[0])


# ---- проверка схемы ---------------------------------------------------------------------------------------------------
@pytest.mark.parametrize("body", [
    {"branches": [branch("a b")]}, {"branches": [branch("x", rounds=0)]}, {"branches": [branch("x", rounds=11)]}, {"branches": [branch("x", rounds=True)]},
    {"branches": [branch("x", carry="чужое")]}, {"branches": [branch("x", stop="с" * 81)]}, {"branches": [branch("x", note="с" * 1001)]}, {"branches": [branch("x"), branch("x")]},
    {"branches": [branch(str(i)) for i in range(9)]}, {"branches": "x"}, {"run": "сразу"}, {"loops": "x"}, {"loops": [["a", "a"]]}, {"loops": [["a", "нет"]]}, {"loops": [["a"]]},
    {"participants": [seat("a", when="иногда"), seat("b")]}, {"participants": [seat("a", sees="всё"), seat("b")]}, {"participants": [seat("a", branch="б!"), seat("b")]},
])
def test_flow_validation_refuses_bad_input(lab, body):
    chat = new_chat(lab, ["a", "b"])
    assert lab.s.handle("chat_update", dict(body, id=chat["id"]), SUPER)[0] == 400


def test_link_between_branches_is_refused(lab):
    chat = new_chat(lab, ["a", "b"])
    rows = [seat("a", branch="p"), seat("b", branch="q")]
    assert lab.s.handle("chat_update", {"id": chat["id"], "participants": rows, "links": [["a", "b"]], "branches": [branch("p"), branch("q")]}, SUPER)[0] == 400
    assert lab.s.handle("chat_update", {"id": chat["id"], "participants": rows, "loops": [["a", "b"]], "branches": [branch("p"), branch("q")]}, SUPER)[0] == 400
    assert act(lab, "chat_update", id=chat["id"], participants=rows, links=[], branches=[branch("p"), branch("q")])["chat"]["branches"]


def test_same_pair_cannot_be_link_and_loop(lab):
    chat = new_chat(lab, ["a", "b"], [["a", "b"]])
    assert lab.s.handle("chat_update", {"id": chat["id"], "loops": [["a", "b"]]}, SUPER)[0] == 400


def test_run_budget_is_limited(lab):
    chat = new_chat(lab, [seat(k) for k in "abcdefgh"])
    assert lab.s.handle("chat_update", {"id": chat["id"], "branches": [branch("p", rounds=6)]}, SUPER)[0] == 400
    assert act(lab, "chat_update", id=chat["id"], branches=[branch("p", rounds=5)])["chat"]["branches"][0]["rounds"] == 5


def test_seat_with_unknown_branch_goes_to_first_and_stale_loop_is_dropped(lab):
    chat = flow_chat(lab, ["a", "b"], [["a", "b"]], [["b", "a"]], [branch("p", rounds=2)])
    fresh = act(lab, "chat_update", id=chat["id"], participants=[seat("a", branch="zzz"), seat("c")], links=[])["chat"]
    assert [s["branch"] for s in fresh["participants"]] == ["p", "p"] and fresh["loops"] == []


def test_removing_branches_clears_seat_branch(lab):
    chat = flow_chat(lab, ["a"], branches=[branch("p")])
    assert "branch" not in act(lab, "chat_update", id=chat["id"], branches=[])["chat"]["participants"][0]


# ---- круги -------------------------------------------------------------------------------------------------------------
def test_rounds_repeat_and_later_rounds_see_previous_answers(lab):
    lab.replies["a"], lab.replies["b"] = (lambda m: "мысль a"), (lambda m: "мысль b")
    chat = flow_chat(lab, ["a", "b"], branches=[branch("p", rounds=3)])
    send(lab, chat, "вопрос")
    rows = done(lab, chat)
    assert len(calls_of(lab, "a")) == 3 and len(calls_of(lab, "b")) == 3
    first, second = prompt(calls_of(lab, "a")[0]), prompt(calls_of(lab, "a")[1])
    assert "Круг" not in first and "мысль b" not in first
    assert "Круг 2 из 3" in second and "=== B ===\nмысль b" in second and "мысль a" in second and "вопрос" in second
    text = [r for r in rows if r["kind"] == "text"]
    assert sorted(r["round"] for r in text) == [1, 1, 2, 2, 3, 3] and all(r["rounds"] == 3 for r in text)


def test_carry_links_passes_only_loop_sources(lab):
    lab.replies["a"], lab.replies["b"], lab.replies["c"] = (lambda m: "от a"), (lambda m: "от b"), (lambda m: "от c")
    chat = flow_chat(lab, ["a", "b", "c"], loops=[["b", "a"]], branches=[branch("p", rounds=2, carry="links")])
    send(lab, chat, "x")
    done(lab, chat)
    assert "=== B ===\nот b" in prompt(calls_of(lab, "a")[1]) and "от c" not in prompt(calls_of(lab, "a")[1])
    assert "от a" not in prompt(calls_of(lab, "c")[1])


def test_loop_makes_author_and_critic_cycle(lab):
    lab.replies["a"], lab.replies["b"] = (lambda m: "черновик"), (lambda m: "замечание")
    chat = flow_chat(lab, ["a", "b"], [["a", "b"]], [["b", "a"]], [branch("p", rounds=2, carry="links")])
    send(lab, chat, "x")
    done(lab, chat)
    assert [c[0] for c in lab.calls] == ["a", "b", "a", "b"]
    assert "замечание" in prompt(calls_of(lab, "a")[1]) and "черновик" in prompt(calls_of(lab, "b")[0])
    assert act(lab, "poll", chat_id=chat["id"])["flows"]["b>a"] == "done"


def test_true_cycle_in_links_still_refused(lab):
    chat = new_chat(lab, ["a", "b"], [["a", "b"]])
    assert lab.s.handle("chat_update", {"id": chat["id"], "links": [["a", "b"], ["b", "a"]]}, SUPER)[0] == 400


def test_custom_round_note_and_own_previous_answer(lab):
    lab.replies["a"] = lambda m: "мой прошлый ответ"
    chat = flow_chat(lab, ["a"], branches=[branch("p", rounds=2, note="Сократи вдвое")])
    send(lab, chat, "x")
    done(lab, chat)
    text = prompt(calls_of(lab, "a")[1])
    assert "Сократи вдвое" in text and "мой прошлый ответ" in text


def test_stop_word_ends_rounds_early_and_is_case_insensitive(lab):
    script = iter(["ещё нет", "Готово, всё верно"])
    lab.replies["a"] = lambda m: next(script)
    chat = flow_chat(lab, ["a"], branches=[branch("p", rounds=5, stop="ГОТОВО")])
    send(lab, chat, "x")
    rows = done(lab, chat)
    assert len(calls_of(lab, "a")) == 2 and any(r["kind"] == "notice" and "Готово".lower() in r["text"].lower() for r in rows)


def test_last_round_seat_runs_even_after_early_stop(lab):
    lab.replies["a"], lab.replies["j"] = (lambda m: "ГОТОВО"), (lambda m: "итог")
    chat = flow_chat(lab, ["a", seat("j", when="last")], [["a", "j"]], branches=[branch("p", rounds=5, stop="готово")])
    send(lab, chat, "x")
    done(lab, chat)
    assert len(calls_of(lab, "a")) == 1 and len(calls_of(lab, "j")) == 1 and "ГОТОВО" in prompt(calls_of(lab, "j")[0])


@pytest.mark.parametrize("when, runs", [("every", 3), ("first", 1), ("later", 2), ("last", 1)])
def test_seat_when(lab, when, runs):
    chat = flow_chat(lab, ["a", seat("j", when=when)], branches=[branch("p", rounds=3)])
    send(lab, chat, "x")
    done(lab, chat)
    assert len(calls_of(lab, "j")) == runs and len(calls_of(lab, "a")) == 3


def test_later_seat_with_one_round_never_runs_and_turn_ends_clean(lab):
    chat = flow_chat(lab, ["a", seat("j", when="later")], branches=[branch("p")])
    send(lab, chat, "x")
    rows = done(lab, chat)
    assert not calls_of(lab, "j") and not [r for r in rows if r["kind"] == "error"]
    assert act(lab, "poll", chat_id=chat["id"])["seats"].get("j", "") != "error"


def test_failed_parent_in_later_round_gives_broken_link_not_stale_answer(lab):
    script = iter(["старый ответ a", {"error": "сбой"}])
    lab.replies["a"], lab.replies["b"] = (lambda m: next(script)), (lambda m: "ответ b")
    chat = flow_chat(lab, ["a", "b"], [["a", "b"]], branches=[branch("p", rounds=2, carry="links")])
    send(lab, chat, "x")
    done(lab, chat)
    assert "старый ответ a" not in prompt(calls_of(lab, "b")[1]) and act(lab, "poll", chat_id=chat["id"])["flows"]["a>b"] == "broken"


def test_stop_button_ends_rounds(lab):
    gate = threading.Event()

    def slow(messages):
        gate.set()
        return "ответ"
    lab.replies["a"] = slow
    chat = flow_chat(lab, ["a"], branches=[branch("p", rounds=10)])
    send(lab, chat, "x")
    gate.wait(10)
    act(lab, "stop", chat_id=chat["id"])
    done(lab, chat)
    assert len(calls_of(lab, "a")) < 10


def test_live_round_progress_in_poll(lab):
    gate, seen = threading.Event(), []

    def reply(messages):
        seen.append(1)
        if len(seen) == 2:
            gate.wait(10)
        return "ответ"
    lab.replies["a"] = reply
    chat = flow_chat(lab, ["a"], branches=[branch("p", rounds=3)])
    send(lab, chat, "x")
    state = wait(lambda: (lambda r: r if r.get("rounds", {}).get("p") == [2, 3] else None)(act(lab, "poll", chat_id=chat["id"])))
    assert "круг 2/3" in state["status"]
    gate.set()
    done(lab, chat)


# ---- ветки -------------------------------------------------------------------------------------------------------------
def two_branches(lab, **fields):
    rows = [seat("a", branch="p"), seat("b", branch="q")]
    return flow_chat(lab, rows, branches=[branch("p"), branch("q")], **fields)


def test_branches_run_at_once_and_do_not_wait_each_other(lab):
    gate = threading.Event()
    lab.replies["a"] = lambda m: "ответ a" if gate.wait(10) else "таймаут"
    lab.replies["c"] = lambda m: gate.set() or "ответ c"
    rows = [seat("a", branch="p"), seat("b", branch="q"), seat("c", branch="q")]
    chat = flow_chat(lab, rows, [["b", "c"]], branches=[branch("p"), branch("q")])
    send(lab, chat, "x")
    assert answers(done(lab, chat))["A"] == "ответ a"          # c на втором уровне своей ветки отработал, пока a в первой ждал


def test_branches_do_not_see_each_other_in_chat_history(lab):
    lab.replies["a"], lab.replies["b"] = (lambda m: "секрет ветки p"), (lambda m: "секрет ветки q")
    chat = two_branches(lab)
    send(lab, chat, "первый")
    done(lab, chat)
    send(lab, chat, "второй")
    done(lab, chat)
    to_a, to_b = json.dumps(calls_of(lab, "a")[1], ensure_ascii=False), json.dumps(calls_of(lab, "b")[1], ensure_ascii=False)
    assert "секрет ветки p" in to_a and "секрет ветки q" not in to_a and "первый" in to_a
    assert "секрет ветки q" in to_b and "секрет ветки p" not in to_b


def test_branches_do_not_leak_through_system_text_or_rounds(lab):
    rows = [seat("a", branch="p"), seat("b", branch="q"), seat("c", branch="q")]
    lab.replies["b"] = lambda m: "только для q"
    chat = flow_chat(lab, rows, branches=[branch("p", rounds=2), branch("q", rounds=2)])
    send(lab, chat, "x")
    done(lab, chat)
    assert all("только для q" not in json.dumps(m, ensure_ascii=False) for m in calls_of(lab, "a"))
    assert "участник команды" not in calls_of(lab, "a")[0][0]["content"] and "участник команды" in calls_of(lab, "b")[0][0]["content"]


def test_each_branch_keeps_its_own_rounds(lab):
    rows = [seat("a", branch="p"), seat("b", branch="q")]
    chat = flow_chat(lab, rows, branches=[branch("p", rounds=3), branch("q", rounds=1)])
    send(lab, chat, "x")
    done(lab, chat)
    assert len(calls_of(lab, "a")) == 3 and len(calls_of(lab, "b")) == 1


def test_items_carry_branch_for_the_log_filter(lab):
    chat = two_branches(lab)
    send(lab, chat, "x")
    rows = [r for r in done(lab, chat) if r["kind"] == "text"]
    assert {(r["branch"], r["branch_name"]) for r in rows} == {("p", "P"), ("q", "Q")}


def test_branch_failure_does_not_touch_the_other(lab):
    lab.replies["a"] = lambda m: {"error": "сбой"}
    chat = two_branches(lab)
    send(lab, chat, "x")
    assert answers(done(lab, chat))["B"]


def test_memory_is_not_written_for_separate_branches(lab):
    captured = []
    lab.deps.memory = lambda t, text: captured.append(text)
    chat = two_branches(lab)
    send(lab, chat, "x")
    done(lab, chat)
    single = new_chat(lab, ["a"])
    send(lab, single, "x")
    done(lab, single)
    assert len(captured) == 1


# ---- запись файлов -------------------------------------------------------------------------------------------------
WRITE = called("write_file", path="a.txt", content="x")


def writes(lab, chat):
    return (lab.s.root / "scratch" / chat["id"] / "a.txt").exists()


def test_branches_running_together_cannot_write(lab):
    lab.replies["a"], lab.replies["b"] = (lambda m: WRITE), (lambda m: WRITE)
    chat = two_branches(lab, mode="acceptEdits")
    send(lab, chat, "x")
    done(lab, chat)
    assert not writes(lab, chat)


def test_branches_in_queue_run_in_order_and_one_seat_can_write(lab):
    script = iter([WRITE, "готово"])
    lab.replies["a"] = lambda m: next(script)
    lab.replies["b"] = lambda m: "ответ b"
    chat = two_branches(lab, run="queue", mode="acceptEdits")
    send(lab, chat, "x")
    done(lab, chat)
    assert [c[0] for c in lab.calls] == ["a", "a", "b"] and writes(lab, chat)


def test_answers_only_seat_gets_no_question_and_no_history(lab):
    lab.replies["a"] = lambda m: "ответ автора"
    chat = new_chat(lab, ["a", seat("b", sees="answers")], [["a", "b"]])
    send(lab, chat, "тайный вопрос")
    done(lab, chat)
    send(lab, chat, "другой вопрос")
    done(lab, chat)
    text = json.dumps(calls_of(lab, "b")[1], ensure_ascii=False)
    assert "ответ автора" in text and "тайный вопрос" not in text and "другой вопрос" not in text


def test_answers_only_seat_without_any_answer_falls_back_to_question(lab):
    chat = new_chat(lab, [seat("b", sees="answers")])
    send(lab, chat, "вопрос")
    done(lab, chat)
    assert "вопрос" in prompt(calls_of(lab, "b")[0])


def test_turn_seat_gets_question_without_history(lab):
    chat = new_chat(lab, [seat("b", sees="turn")])
    send(lab, chat, "старый вопрос")
    done(lab, chat)
    send(lab, chat, "новый вопрос")
    done(lab, chat)
    text = json.dumps(calls_of(lab, "b")[1], ensure_ascii=False)
    assert "новый вопрос" in text and "старый вопрос" not in text


# ---- сохранение ------------------------------------------------------------------------------------------------------
FLOW = {"participants": [seat("a", branch="p", when="last"), seat("b", branch="q")], "links": [], "loops": [], "branches": [branch("p", rounds=2), branch("q")], "run": "queue"}


def test_team_save_keeps_whole_flow(lab):
    act(lab, "team_save", **FLOW)
    chat = act(lab, "chat_create")["chat"]
    assert chat["run"] == "queue" and [b["id"] for b in chat["branches"]] == ["p", "q"] and chat["participants"][0]["when"] == "last"


def test_project_keeps_whole_flow(lab):
    project = act(lab, "project_create", name="Сайт", **FLOW)["project"]
    chat = act(lab, "chat_create", project_id=project["id"])["chat"]
    assert chat["run"] == "queue" and chat["branches"][0]["rounds"] == 2


def test_chat_create_with_flow(lab):
    chat = act(lab, "chat_create", **FLOW)["chat"]
    assert chat["branches"][1]["id"] == "q" and chat["participants"][1]["branch"] == "q"


def test_flow_library_save_replace_delete(lab):
    saved = act(lab, "flow_save", name="Сравнение", **FLOW)["settings"]["flows"]
    assert [f["name"] for f in saved] == ["Сравнение"] and saved[0]["branches"][0]["rounds"] == 2
    again = act(lab, "flow_save", name="Сравнение", participants=[seat("a")], links=[])["settings"]["flows"]
    assert len(again) == 1 and again[0]["id"] == saved[0]["id"] and len(again[0]["participants"]) == 1
    assert act(lab, "flow_delete", id=saved[0]["id"])["settings"]["flows"] == []


def test_flow_library_is_validated_limited_and_private(lab):
    assert lab.s.handle("flow_save", {"name": "", **FLOW}, SUPER)[0] == 400
    assert lab.s.handle("flow_save", {"name": "x", **dict(FLOW, run="сразу")}, SUPER)[0] == 400
    for i in range(30):
        act(lab, "flow_save", name="Р%d" % i, participants=[seat("a")], links=[])
    assert lab.s.handle("flow_save", {"name": "лишний", "participants": [seat("a")], "links": []}, SUPER)[0] == 400
    act(lab, "chat_create", ADMIN, participants=[seat("a")], links=[])
    assert not act(lab, "bootstrap", ADMIN)["settings"].get("flows")


def test_flow_library_refuses_model_not_allowed_for_role(lab):
    assert lab.s.handle("flow_save", {"name": "x", "participants": [seat("a", engine="cli:claude")], "links": []}, ADMIN)[0] == 403


# ---- находки ревью --------------------------------------------------------------------------------------------------
def memory_probe(lab):
    seen = []
    lab.deps.context = lambda target, t, cloud=False, memory=True: seen.append(memory) or ("ПАМЯТЬ ХАБА" if memory else "")
    return seen


@pytest.mark.parametrize("sees, recall", [("all", True), ("turn", False), ("answers", False)])
def test_seat_without_history_gets_no_hub_memory_on_own_models(lab, sees, recall):
    seen = memory_probe(lab)
    mid = act(lab, "own_save", name="М", url="http://127.0.0.1:9/v1")["own_models"][0]["id"]
    chat = new_chat(lab, [seat("m", engine="own:" + mid, name="М", sees=sees)])
    send(lab, chat, "x")
    done(lab, chat)
    assert seen == [recall]


def test_seat_without_history_asks_node_to_skip_memory(lab):
    chat = new_chat(lab, ["a", seat("b", sees="answers")], [["a", "b"]])
    send(lab, chat, "x")
    done(lab, chat)
    options = {c[0]: c[2] for c in lab.calls}
    assert not options["a"].get("_memory_disabled") and options["b"]["_memory_disabled"] is True


def test_seat_without_history_asks_sky_to_skip_memory(lab):
    calls = []
    lab.deps.sky_call = lambda agent, system, user, t, effort="", memory=True: calls.append(memory) or {"ok": True, "content": "ответ"}
    chat = new_chat(lab, [seat("c", engine="sky:gem", name="Облако", sees="turn")])
    send(lab, chat, "x")
    done(lab, chat)
    assert calls == [False]


def test_blind_seat_does_not_get_skill_text(lab):
    lab.s.registry.expand = lambda text, off: (text, "скилл с тайным аргументом")
    lab.replies["a"] = lambda m: "ответ автора"
    chat = new_chat(lab, ["a", seat("b", sees="answers")], [["a", "b"]])
    send(lab, chat, "x")
    done(lab, chat)
    assert "тайным аргументом" in json.dumps(calls_of(lab, "a"), ensure_ascii=False) and "тайным аргументом" not in json.dumps(calls_of(lab, "b"), ensure_ascii=False)


def merged_after_branches(lab, **move):
    lab.replies["a"], lab.replies["b"] = (lambda m: "секрет p"), (lambda m: "секрет q")
    chat = two_branches(lab)
    send(lab, chat, "x")
    done(lab, chat)
    return chat


def test_merging_branches_does_not_open_their_answers(lab):
    chat = merged_after_branches(lab)
    act(lab, "chat_update", id=chat["id"], participants=[seat("a", branch="p"), seat("b", branch="p")])
    send(lab, chat, "y")
    done(lab, chat)
    to_a, to_b = json.dumps(calls_of(lab, "a")[1], ensure_ascii=False), json.dumps(calls_of(lab, "b")[1], ensure_ascii=False)
    assert "секрет p" in to_a and "секрет q" not in to_a and "секрет q" in to_b      # b сам перешёл в p и читает её, а его ответ из q для a закрыт


def test_dropping_all_branches_does_not_open_their_answers(lab):
    chat = merged_after_branches(lab)
    act(lab, "chat_update", id=chat["id"], branches=[])
    send(lab, chat, "y")
    done(lab, chat)
    assert "секрет q" not in json.dumps(calls_of(lab, "a")[1], ensure_ascii=False)


def test_old_answers_without_branch_stay_with_their_author_when_split(lab):
    lab.replies["a"], lab.replies["b"] = (lambda m: "старый a"), (lambda m: "старый b")
    chat = new_chat(lab, ["a", "b"])
    send(lab, chat, "x")
    done(lab, chat)
    act(lab, "chat_update", id=chat["id"], participants=[seat("a", branch="p"), seat("b", branch="q")], branches=[branch("p"), branch("q")])
    send(lab, chat, "y")
    done(lab, chat)
    to_a = json.dumps(calls_of(lab, "a")[1], ensure_ascii=False)
    assert "старый a" in to_a and "старый b" not in to_a


def test_new_branch_ids_keep_own_answers_and_moved_seat_leaves_old_mates(lab):
    chat = merged_after_branches(lab)
    rows = [seat("a", branch="x"), seat("b", branch="y")]
    act(lab, "chat_update", id=chat["id"], participants=rows, branches=[branch("x"), branch("y")])
    send(lab, chat, "y")
    done(lab, chat)
    assert "секрет p" in json.dumps(calls_of(lab, "a")[1], ensure_ascii=False)


def test_member_moved_away_is_hidden_from_former_mates(lab):
    lab.replies["a"], lab.replies["b"], lab.replies["c"] = (lambda m: "от a"), (lambda m: "от b"), (lambda m: "от c")
    chat = flow_chat(lab, [seat("a", branch="p"), seat("b", branch="p"), seat("c", branch="q")], branches=[branch("p"), branch("q")])
    send(lab, chat, "x")
    done(lab, chat)
    act(lab, "chat_update", id=chat["id"], participants=[seat("a", branch="p"), seat("b", branch="q"), seat("c", branch="q")])
    send(lab, chat, "y")
    done(lab, chat)
    to_a, to_b = json.dumps(calls_of(lab, "a")[1], ensure_ascii=False), json.dumps(calls_of(lab, "b")[1], ensure_ascii=False)
    assert "от b" not in to_a and "от b" in to_b and "от c" in to_b                  # пришедший в ветку читает её прошлые ответы


def test_chat_without_flow_keeps_shared_history(lab):
    lab.replies["a"], lab.replies["b"] = (lambda m: "мысль a"), (lambda m: "мысль b")
    chat = new_chat(lab, ["a", "b"])
    send(lab, chat, "x")
    done(lab, chat)
    send(lab, chat, "y")
    done(lab, chat)
    assert "мысль b" in json.dumps(calls_of(lab, "a")[1], ensure_ascii=False)


def test_final_seat_without_links_gets_answers_after_early_stop(lab):
    lab.replies["a"] = lambda m: "ГОТОВО, вот решение"
    chat = flow_chat(lab, ["a", seat("j", when="last", sees="answers")], branches=[branch("p", rounds=5, stop="готово")])
    send(lab, chat, "тайный вопрос")
    done(lab, chat)
    text = prompt(calls_of(lab, "j")[0])
    assert "вот решение" in text and "тайный вопрос" not in text and "раньше срока" in text


def test_nobody_scheduled_is_reported(lab):
    chat = new_chat(lab, [seat("a", when="later")])
    send(lab, chat, "x")
    rows = done(lab, chat)
    assert not lab.calls and any(r["kind"] == "notice" and "ни одна модель" in r["text"] for r in rows)


def test_unscheduled_source_is_not_a_broken_link(lab):
    lab.replies["b"] = lambda m: "ГОТОВО"
    chat = flow_chat(lab, [seat("a", when="later"), "b"], [["a", "b"]], branches=[branch("p", rounds=3, stop="готово")])
    send(lab, chat, "x")
    done(lab, chat)
    assert "a>b" not in act(lab, "poll", chat_id=chat["id"])["flows"]


@pytest.mark.parametrize("body", [{"loops": [[["x"], "a"]]}, {"loops": [["a", {"k": 1}]]}, {"links": [[["x"], "a"]]}, {"links": 5}, {"links": True}, {"branches": [branch("p\n")]}])
def test_wrong_types_are_refused_not_crashed(lab, body):
    chat = new_chat(lab, ["a", "b"])
    assert lab.s.handle("chat_update", dict(body, id=chat["id"]), SUPER)[0] == 400
