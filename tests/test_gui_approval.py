"""GUI policy and approval gates; all desktop input is replaced with a recorder."""
import threading
import shutil
import subprocess
from pathlib import Path

import pytest

from test_aml_gui import h, setup_runner


@pytest.mark.parametrize("decision", [True, False, "cancel", "revoke"])
def test_confirm_blocks_input_until_decision_and_rechecks_access(monkeypatch, decision):
    runner, store = setup_runner(monkeypatch)
    calls, output = [], []
    ready = threading.Event()
    cancel = threading.Event()
    update = store.update_message

    def updated(tid, mid, **patch):
        update(tid, mid, **patch)
        if patch.get("status") == "pending":
            assert mid in runner.pending  # buttons cannot race registration
            ready.set()

    monkeypatch.setattr(store, "update_message", updated)
    monkeypatch.setattr(h, "node_exec", lambda *args, **kwargs: calls.append(args) or {"ok": True})
    runner.active["task"] = {"thread_id": "gui-test", "mode": "single"}
    runner.cancel_flags["task"] = cancel
    worker = threading.Thread(target=lambda: output.append(runner._run_gui_call(
        "gui-test", "task", "windows", {"action": "key", "args": {"key": "ENTER"}, "_approve": "confirm"}, cancel)))
    worker.start()
    try:
        assert ready.wait(3)
        assert calls == []
        mid = store.thread["messages"][-1]["id"]
        if decision == "cancel":
            runner.cancel(task_id="task")
        else:
            if decision == "revoke":
                h.config.nodes["windows"]["gui_enabled"] = False
            assert runner.approve(mid, decision is True or decision == "revoke", by="test-admin")
        worker.join(3)
        assert not worker.is_alive()
        assert len(calls) == (1 if decision is True else 0)
        assert not runner.pending
        assert store.thread["messages"][-1]["status"] == "done"
        assert store.thread["messages"][-1]["ok"] == (decision is True)
        if decision is False:
            assert "отклонено" in output[0][0]
    finally:
        cancel.set()
        worker.join(3)


def test_auto_override_ignores_global_confirm_but_keeps_node_gate(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.settings["tools"], "gui_approve", "confirm")
    calls = []
    monkeypatch.setattr(h, "node_exec", lambda *args, **kwargs: calls.append(args) or {"ok": True})
    call = {"action": "type", "args": {"text": "private-input-marker"}, "_approve": "auto"}
    runner._run_gui_call("gui-test", "task", "windows", call, threading.Event())
    assert len(calls) == 1 and not runner.pending
    assert "private-input-marker" not in str(store.thread["messages"])
    h.config.nodes["windows"]["gui_enabled"] = False
    runner._run_gui_call("gui-test", "task", "windows", call, threading.Event())
    assert len(calls) == 1 and not store.thread["messages"][-1]["ok"]


def test_screenshot_never_waits_for_approval(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.settings["tools"], "gui_approve", "confirm")
    monkeypatch.setattr(h, "node_exec", lambda *args, **kwargs: {
        "ok": True, "output": {"data_url": "data:image/png;base64,test", "width": 1, "height": 1}})
    _, image = runner._run_gui_call("gui-test", "task", "windows", {"action": "screenshot"}, threading.Event())
    assert image and not runner.pending


@pytest.mark.parametrize("override,expected", [("default", "confirm"), ("auto", "auto"), ("confirm", "confirm")])
def test_run_policy_is_snapshotted_and_override_does_not_persist(monkeypatch, override, expected):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.settings["tools"], "gui_approve", "confirm")
    monkeypatch.setattr(store, "set_meta", lambda tid, **patch: store.thread.update(patch), raising=False)
    captured = []

    class DeferredWorker:
        def __init__(self, *, args, **kwargs):
            captured.append(args[4])
        def start(self):
            pass

    monkeypatch.setattr(h.threading, "Thread", DeferredWorker)
    task, error = runner.start("gui-test", "single", "moderator", "Task",
                               {"gui": True, "gui_node": "windows", "gui_approve": override})
    assert task and error is None
    assert captured[0]["_gui_approve"] == expected
    assert store.thread["messages"][-1]["gui_approve"] == expected
    assert "gui_approve" not in store.thread
    monkeypatch.setitem(h.config.settings["tools"], "gui_approve", "auto")
    assert captured[0]["_gui_approve"] == expected
    runner.active.clear()
    task, error = runner.start("gui-test", "single", "moderator", "Next task", {"gui": True, "gui_node": "windows"})
    assert task and error is None
    assert captured[1]["_gui_approve"] == "auto"


def test_rejected_action_does_not_trigger_verification_screenshot(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    actions = []
    replies = iter(['```gui\n{"action":"key","args":{"key":"ENTER"}}\n```', 'Done'])
    monkeypatch.setattr(runner, "_run_one", lambda *args: {"content": next(replies)})

    def gui(tid, task, node, call, cancel):
        actions.append(call["action"])
        return ("Dev Mode: снимок", "data:image/png;base64,test") if call["action"] == "screenshot" else ("Dev Mode: действие отклонено администратором", None)

    monkeypatch.setattr(runner, "_run_gui_call", gui)
    runner._tool_loop("gui-test", "task", "moderator", [], {"content": '```gui\n{"action":"screenshot"}\n```'},
                      {"_gui_node": "windows", "_gui_approve": "confirm"}, threading.Event(), tools=False, gui=True)
    assert actions == ["screenshot", "key"]


def test_policy_api_validation_and_user_permissions_on_isolated_hub(hub):
    admin, user = hub["admin"], hub["user"]
    original = admin.call("/api/settings")[1]["settings"]["tools"]["gui_approve"]
    try:
        assert user.call("/api/settings", {"tools": {"gui_approve": "auto"}})[0] == 403
        assert admin.call("/api/settings", {"tools": {"gui_approve": "invalid"}})[0] == 400
        assert admin.call("/api/settings")[1]["settings"]["tools"]["gui_approve"] == original
        assert admin.call("/api/settings", {"tools": {"gui_approve": "confirm"}})[0] == 200
        assert "tools" not in user.call("/api/state")[1]["settings"]
        assert user.call("/api/tools/approve", {"call_id": "fake", "approve": True})[0] == 403
        assert user.call("/api/execute", {"prompt": "GUI", "devmode": True, "gui_approve": "auto"})[0] == 403
    finally:
        assert admin.call("/api/settings", {"tools": {"gui_approve": original}})[0] == 200


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend checks")
def test_composer_override_resets_after_success_only_and_settings_save():
    script = r'''
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const elements = new Map();
const ctx = vm.createContext({
  $: id => { if (!elements.has(id)) elements.set(id, {value:'',checked:false,style:{},options:[{}]}); return elements.get(id); },
  State: {isAdmin:true,currentThreadId:'thread',settings:{tools:{gui_approve:'confirm'}}},
  esc: value=>String(value),
  UI: {toast(){}}, Lab: {isLabMode:()=>false}, Sky: {allowed:()=>false}, Poll: {tick(){}},
});
const app = fs.readFileSync('web/app.js','utf8');
vm.runInContext(app.slice(app.indexOf('const Chat ='), app.indexOf('// Nodes strip')),ctx);
const Chat = vm.runInContext('Chat',ctx);
Chat.params = ()=>({}); Chat.renderAttach = ()=>{}; Chat.loadThread = ()=>{};
const el = id=>ctx.$(id);
el('devModeOn').checked=true; el('guiTargetNode').value='windows';
const requests=[];
ctx.api=async(path,body)=>{requests.push(body); return {thread_id:'thread'};};
(async()=>{
  for (const mode of ['single','aml','pipeline','hybrid']) {
    Chat.mode=mode; Chat.pipelineDraft={stages:[{nodes:[{key:'a'}]},{nodes:[{key:'b'}]}]}; Chat.planDraft=Chat.pipelineDraft;
    el('guiApproval').value='auto'; el('taskInput').value='Task';
    await Chat.submit();
    assert.equal(requests.at(-1).gui_approve,'auto');
    assert.equal(el('guiApproval').value,'default');
    el('taskInput').value='Next'; await Chat.submit();
    assert.equal(requests.at(-1).gui_approve,'default');
  }
  // hybrid: Agent PC and Dev Mode go to the server; 'no chat history' is sent with every mode
  el('toolsOn').checked=true; el('noHistory').checked=true; Chat.mode='hybrid'; el('taskInput').value='Hybrid';
  await Chat.submit();
  assert.equal(requests.at(-1).tools,true); assert.equal(requests.at(-1).devmode,true);
  assert.equal(requests.at(-1).no_history,true); assert.ok(requests.at(-1).plan);
  el('noHistory').checked=false; el('toolsOn').checked=false;
  ctx.api=async()=>{throw new Error('offline');};
  el('taskInput').value='Retry'; el('guiApproval').value='confirm';
  await Chat.submit(); assert.equal(el('guiApproval').value,'confirm');
  Chat.refreshGuiApproval();
  assert.match(el('guiApproval').options[0].textContent,/подтверждать/);
  const views = fs.readFileSync('web/views.js','utf8');
  vm.runInContext(views.slice(views.indexOf('const Settings ='),views.indexOf('const Agent =')),ctx);
  const Settings = vm.runInContext('Settings',ctx);
  el('connForm').querySelectorAll=()=>[{disabled:false,type:'select',value:'auto',dataset:{s:'tools',k:'gui_approve'}}];
  let saved;
  ctx.api=async(path,body)=>{saved=body;return {settings:{connection:{tunnel_host:'127.0.0.1'},tools:body.tools}};};
  await Settings.saveConn(); assert.deepEqual(JSON.parse(JSON.stringify(saved.tools)),{gui_approve:'auto'});
})().catch(err=>{console.error(err);process.exitCode=1;});
'''
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=Path(__file__).resolve().parent.parent,
                            capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert result.returncode == 0, result.stderr
