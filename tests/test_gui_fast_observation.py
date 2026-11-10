"""Bounded GUI observations preserve physical coordinates and input gates."""
import base64
import struct
import threading
import zlib

import pytest

from test_aml_gui import h, setup_runner, result
import node_agent as node
from integrations.gui_agent.worker import validate


def test_tool_loop_requests_bounded_observation_and_maps_click(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    calls = []
    def execute(key, action, args, **kwargs):
        calls.append((action, dict(args)))
        if action == "gui_screenshot":
            assert args["max_width"] == 1280 and args["max_height"] == 800
            return {"ok": True, "output": {"data_url": "data:image/png;base64,test",
                "width": 1280, "height": 720, "screen_width": 1920, "screen_height": 1080}}
        return {"ok": True, "output": {}}
    replies = iter([result('```gui\n{"action":"click","args":{"x":640,"y":360}}\n```'), result("Done")])
    monkeypatch.setattr(h, "node_exec", execute)
    monkeypatch.setattr(runner, "_run_one", lambda *a: next(replies))
    runner._tool_loop("gui-test", "task", "moderator", [],
        result('```gui\n{"action":"screenshot"}\n```'), {"_gui_node": "windows"},
        threading.Event(), tools=False, gui=True)
    assert calls[1] == ("gui_click", {"x": 960, "y": 540, "screen_width": 1920, "screen_height": 1080})
    assert [a for a, _ in calls] == ["gui_screenshot", "gui_click", "gui_screenshot"]


@pytest.mark.parametrize("action,args,expected", [
    ("click", {"x":1279,"y":719}, {"x":1919,"y":1079}),
    ("move", {"x":0,"y":0}, {"x":0,"y":0}),
    ("drag", {"start_x":0,"start_y":719,"x":1279,"y":0}, {"start_x":0,"start_y":1079,"x":1919,"y":0}),
])
def test_view_coordinates_are_mapped_before_execution(monkeypatch, action, args, expected):
    runner, store = setup_runner(monkeypatch)
    calls = []
    monkeypatch.setattr(h, "node_exec", lambda key, act, values, **kw:
        calls.append(dict(values)) or {"ok": True, "output": {}})
    view = {"width":1280,"height":720,"screen_width":1920,"screen_height":1080}
    runner._run_gui_call("gui-test", "task", "windows", {"action":action,"args":args,"_view":view}, threading.Event())
    assert calls == [dict(expected,screen_width=1920,screen_height=1080)]
    assert args != calls[0], "Caller arguments must remain in observed-image coordinates"


@pytest.mark.parametrize("x", [-1,1280,0.5,True,float("nan")])
def test_invalid_observed_coordinates_do_not_execute(monkeypatch,x):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(h,"node_exec",lambda *a,**kw: pytest.fail("Invalid coordinate executed"))
    text,image=runner._run_gui_call("gui-test","task","windows",{"action":"click","args":{"x":x,"y":0},
        "_view":{"width":1280,"height":720,"screen_width":1920,"screen_height":1080}},threading.Event())
    assert "ошибка" in text.lower() and image is None


def test_changed_desktop_dimensions_fail_closed_in_input_worker():
    with pytest.raises(ValueError, match="dimensions"):
        validate("gui_click",{"x":1,"y":1,"screen_width":1920,"screen_height":1080},1280,720)


def test_stdlib_png_preserves_colors_and_top_down_orientation():
    # Windows DIB: bottom row first, BGRA pixels.
    pixels=bytes([255,0,0,0, 0,255,255,0, 0,0,255,0, 0,255,0,0])
    encoded=node.gui_png(pixels,2,2)
    assert encoded.startswith(b"\x89PNG\r\n\x1a\n")
    pos=8; compressed=b""
    while pos<len(encoded):
        size=struct.unpack(">I",encoded[pos:pos+4])[0]
        kind=encoded[pos+4:pos+8]
        if kind==b"IDAT": compressed+=encoded[pos+8:pos+8+size]
        pos+=12+size
    assert zlib.decompress(compressed)==b"\x00\xff\x00\x00\x00\xff\x00\x00\x00\x00\xff\xff\xff\x00"


def test_capture_bounds_keep_aspect_ratio_and_never_upscale():
    assert node.gui_capture_size(1920,1080,{"max_width":1280,"max_height":800})==(1280,720)
    assert node.gui_capture_size(1280,720,{"max_width":1920,"max_height":1080})==(1280,720)
    assert node.gui_capture_size(3840,2160,{"max_width":1280,"max_height":800})==(1280,720)
    assert node.gui_capture_size(1920,1080,{})==(1920,1080)
    with pytest.raises(ValueError): node.gui_capture_size(1920,1080,{"max_width":True})


@pytest.mark.skipif(not node.IS_WIN, reason="Windows foreground guard")
def test_fast_capture_keeps_optional_foreground_guard(monkeypatch):
    monkeypatch.setenv("BLACKFOX_GUI_TARGET_HWND", "-1")
    monkeypatch.setattr(node, "_run_gui_action", lambda *a: pytest.fail("Capture reached after foreground changed"))
    res = node.run_gui_action("gui_screenshot", {"max_width":1280,"max_height":800})
    assert res["ok"] is False and "foreground" in res["error"]


def test_fast_model_marker_is_limited_to_gui_system_prompt(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    marker = "[BLACKFOX_GUI_FAST_V1]"
    assert h.gui_system_prompt("windows").splitlines()[0] == marker
    assert marker not in h.tools_system_prompt("windows")
    assert marker not in (runner._system_for("moderator", "Inspect", {}, True) or "")


@pytest.mark.parametrize("effort", ["low","medium","high"])
def test_explicit_reasoning_effort_keeps_fast_marker_out(monkeypatch,effort):
    setup_runner(monkeypatch)
    assert "[BLACKFOX_GUI_FAST_V1]" not in h.gui_system_prompt("windows","moderator",effort)


@pytest.mark.parametrize("model,expected", [("qwen3.6-27b-coder-uncensored","normalized_1000"),
    ("Qwen/Qwen3.6-27B","normalized_1000"),("qwen3.5-9b","pixels"),("moderator","pixels")])
def test_coordinate_profile_is_fixed_by_executor_model(monkeypatch,model,expected):
    setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.nodes["moderator"],"model",model)
    assert h.gui_coordinate_space("moderator")==expected
    monkeypatch.setitem(h.config.nodes["moderator"],"gui_coordinate_space","pixels")
    assert h.gui_coordinate_space("moderator")=="pixels"


def test_qwen_normalized_coordinates_use_executor_profile_and_desktop_geometry(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.nodes["moderator"],"model","qwen3.6-27b-coder-uncensored")
    calls=[]
    def execute(key,action,args,**kw):
        calls.append((action,dict(args)))
        return {"ok":True,"output":{"data_url":"data:image/png;base64,test","width":1280,"height":720,
            "screen_width":1920,"screen_height":1080}}
    replies=iter([result('```gui\n{"action":"click","args":{"x":175,"y":320}}\n```'),result("Done")])
    monkeypatch.setattr(h,"node_exec",execute)
    monkeypatch.setattr(runner,"_run_one",lambda *a:next(replies))
    runner._tool_loop("gui-test","task","moderator",[],result('```gui\n{"action":"screenshot"}\n```'),
        {"_gui_node":"windows"},threading.Event(),tools=False,gui=True)
    assert calls[1][1] == {"x":336,"y":345,"screen_width":1920,"screen_height":1080}
    prompt=h.gui_system_prompt("windows","moderator")
    assert "0..1000" in prompt and "не нормализуй" not in prompt


@pytest.mark.parametrize("x,y,expected", [(1000,1000,{"x":1919,"y":1079}),(0,0,{"x":0,"y":0})])
def test_normalized_endpoints_are_not_inferred_as_pixels(monkeypatch,x,y,expected):
    runner, store=setup_runner(monkeypatch); calls=[]
    monkeypatch.setattr(h,"node_exec",lambda key,action,args,**kw:calls.append(args) or {"ok":True})
    runner._run_gui_call("gui-test","task","windows",{"action":"click","args":{"x":x,"y":y},
        "_coordinate_space":"normalized_1000","_view":{"width":1280,"height":720,"screen_width":1920,"screen_height":1080}},threading.Event())
    assert calls==[dict(expected,screen_width=1920,screen_height=1080)]


def test_failed_bootstrap_screenshot_stops_before_model_or_success(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(h,"node_exec",lambda *a,**kw:{"ok":False,"error":"Capture unavailable"})
    calls=[]
    monkeypatch.setattr(h,"query_llm",lambda *a,**kw:calls.append(1) or result("Done"))
    legacy={"mode":"single","responses":[]}
    runner._worker("task","gui-test",{"stages":[{"name":"GUI","nodes":[{"key":"moderator"}]}]},
        "Inspect",{"_gui":True,"_gui_node":"windows"},{},True,threading.Event(),legacy)
    assert legacy["status"] == "failed"
    assert not calls
    assert "снимок" in legacy["responses"][0]["error"]
    assert not any(m.get("role")=="assistant" and m.get("status")=="done" for m in store.thread["messages"])


@pytest.mark.parametrize("max_steps", [2,8])
def test_failed_verification_screenshot_cannot_become_plain_success(monkeypatch,max_steps):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.settings["tools"],"max_steps",max_steps)
    shots=[]
    def gui(tid,task,node_key,call,cancel):
        if call["action"]=="screenshot":
            shots.append(1)
            return ("Screen received","data:image/png;base64,test") if len(shots)==1 else ("ошибка: capture unavailable",None)
        return "Key executed",None
    replies=iter([result('```gui\n{"action":"key","args":{"key":"ENTER"}}\n```'),result("Done")])
    monkeypatch.setattr(runner,"_run_gui_call",gui)
    monkeypatch.setattr(runner,"_run_one",lambda *a:next(replies))
    answer=runner._tool_loop("gui-test","task","moderator",[],result('```gui\n{"action":"screenshot"}\n```'),
        {"_gui_node":"windows"},threading.Event(),tools=False,gui=True)
    assert answer.get("execution_stopped")=="unverified" and "error" in answer


def test_worker_marks_unverified_gui_result_as_failed(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(runner,"_tool_loop",lambda *a,**kw:
        dict(result("Done"),error="No verification screenshot",execution_stopped="unverified"))
    legacy={"mode":"single","responses":[]}
    runner._worker("task","gui-test",{"stages":[{"name":"GUI","nodes":[{"key":"moderator"}]}]},
        "Inspect",{"_gui":True,"_gui_node":"windows"},{},True,threading.Event(),legacy)
    assert legacy["status"] == "failed"


def test_repeat_guidance_only_suggests_available_tools(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    click=result('```gui\n{"action":"click","args":{"x":10,"y":10}}\n```')
    replies=iter([click,click,click,result("Stopped")]); prompts=[]
    monkeypatch.setattr(runner,"_run_gui_call",lambda tid,task,node_key,call,cancel:
        ("Observed","data:image/png;base64,test" if call["action"]=="screenshot" else None))
    def query(tid,task,node_key,messages,opts,cancel):
        last=messages[-1]["content"]
        prompts.append(last[-1]["text"] if isinstance(last,list) else last)
        return next(replies)
    monkeypatch.setattr(runner,"_run_one",query)
    runner._tool_loop("gui-test","task","moderator",[],result('```gui\n{"action":"screenshot"}\n```'),
        {"_gui_node":"windows"},threading.Event(),tools=False,gui=True)
    warnings=[p for p in prompts if "повторный" in p or "ЗАБЛОКИРОВАНО" in p]
    assert warnings
    assert all("WIN" not in p and "run:powershell" not in p for p in warnings)


@pytest.mark.parametrize("mode", ["single", "pipeline", "hybrid"])
def test_executor_first_model_call_already_has_screen_and_original_task(monkeypatch, mode):
    runner, store = setup_runner(monkeypatch)
    task = "Inspect this screen; do not click or type."
    store.add_message("gui-test", {"role":"user", "task_id":"task", "content":task})
    stages = [["moderator"]] if mode == "single" else [["a"], ["moderator"]]
    if mode == "hybrid": stages[-1].append("b")
    plan = {"stages":[{"name":"Stage " + str(i), "nodes":[{"key":key} for key in keys], "context":"all"}
                      for i,keys in enumerate(stages)]}
    observations, model_calls = [], []
    def observe(tid, task_id, node_key, call, cancel):
        observations.append((node_key, call["action"]))
        return "Screen received", "data:image/png;base64,test"
    def query(node_key, messages, opts, **kwargs):
        model_calls.append(node_key)
        if node_key == "moderator":
            assert observations == [("windows","screenshot")]
            assert messages[-1]["content"][0]["type"] == "image_url"
            assert messages[-1]["content"][-1]["text"].endswith(task)
        return result("Observation complete", node_key)
    monkeypatch.setattr(runner,"_run_gui_call",observe)
    monkeypatch.setattr(h,"query_llm",query)
    legacy={"mode":mode,"responses":[]}
    runner._worker("task","gui-test",plan,task,{"_gui":True,"_gui_node":"windows"}, {},True,threading.Event(),legacy)
    assert legacy["status"] == "completed", legacy
    assert model_calls.count("moderator") == 1
    assert observations == [("windows","screenshot")]
    assert not any(m.get("role")=="assistant" and "```gui" in m.get("content","") for m in store.thread["messages"])
