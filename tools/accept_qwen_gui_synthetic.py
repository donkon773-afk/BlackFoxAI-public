"""Exercise the candidate TaskRunner on a synthetic desktop, never physical input.

Run with --self-test first (no network), then --live to use the configured Mac
model. Pillow is a harness dependency only; the hub remains stdlib-only.
"""
from __future__ import annotations

import argparse
import base64
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import threading
import time
import uuid

from PIL import Image, ImageDraw, ImageFont


ROOT = Path(__file__).resolve().parents[1]
TASK = "Открой Vim и сделай фон редактора чёрным с помощью видимых кнопок интерфейса. Проверь результат на экране."
THREAD_ID = "synthetic-gui-acceptance"
TASK_ID = "synthetic-gui-task"
GUI_NODE = "synthetic-desktop"
MODEL_NODE = "macbook-model"


class MemoryThreads:
    def __init__(self):
        self.thread = {"id": THREAD_ID, "node": GUI_NODE, "messages": [], "mode": "single"}

    def get(self, _tid):
        return self.thread

    def history_for(self, *args, **kwargs):
        return []

    def add_message(self, _tid, message):
        message = dict(message, id=str(len(self.thread["messages"])))
        self.thread["messages"].append(message)
        return message

    def update_message(self, _tid, mid, **patch):
        next(m for m in self.thread["messages"] if m["id"] == mid).update(patch)


class SyntheticDesktop:
    width, height = 1920, 1080
    vim_rect = (180, 250, 500, 440)
    black_rect = (1400, 120, 1740, 230)

    def __init__(self, report_dir):
        self.state = "desktop"
        self.events = []
        self.observations = {}
        self.report_dir = report_dir
        self.started = time.monotonic()
        self.last_size = None

    @staticmethod
    def font(size):
        for filename in ("C:/Windows/Fonts/segoeui.ttf", "DejaVuSans.ttf"):
            try:
                return ImageFont.truetype(filename, size)
            except OSError:
                pass
        return ImageFont.load_default(size=size)

    def render(self):
        image = Image.new("RGB", (self.width, self.height), "#dce5ef")
        draw = ImageDraw.Draw(image)
        draw.rectangle((0, 0, self.width, 78), fill="#24384e")
        draw.text((35, 15), "Desktop" if self.state == "desktop" else "Vim", font=self.font(38), fill="white")
        if self.state == "desktop":
            for rect, text in ((self.vim_rect, "Vim"), ((680, 250, 1000, 440), "Browser"), ((1180, 250, 1500, 440), "Files")):
                draw.rounded_rectangle(rect, radius=16, fill="white", outline="#6f859b", width=4)
                draw.text(((rect[0] + rect[2]) // 2, (rect[1] + rect[3]) // 2), text, font=self.font(48), fill="#12283f", anchor="mm")
        else:
            draw.text((90, 145), "Background", font=self.font(38), fill="#12283f")
            draw.rounded_rectangle((990, 120, 1330, 230), radius=12, fill="white", outline="#6f859b", width=4)
            draw.text((1160, 175), "White", font=self.font(42), fill="#12283f", anchor="mm")
            draw.rounded_rectangle(self.black_rect, radius=12, fill="#222222", outline="#6f859b", width=4)
            draw.text((1570, 175), "Black", font=self.font(42), fill="white", anchor="mm")
            black = self.state == "black-editor"
            draw.rectangle((70, 280, 1850, 1000), fill="black" if black else "white", outline="#6f859b", width=3)
            draw.text((110, 320), "Welcome to Vim", font=self.font(40), fill="white" if black else "#101010")
            draw.text((110, 405), "Untitled", font=self.font(30), fill="#b3b3b3" if black else "#555555")
            draw.text((90, 1020), "NORMAL    Untitled", font=self.font(28), fill="#24384e")
        return image

    @staticmethod
    def contains(rect, x, y):
        return rect[0] <= x <= rect[2] and rect[1] <= y <= rect[3]

    def execute(self, node, action, args, **_kwargs):
        # No call-through exists: even an unexpected command cannot reach a node.
        if node != GUI_NODE or action not in {"gui_screenshot", "gui_click", "gui_move", "gui_key", "gui_type", "gui_scroll", "gui_drag"}:
            raise AssertionError("Unexpected node or non-GUI action rejected")
        event = {"action": action, "at_ms": round((time.monotonic() - self.started) * 1000), "state_before": self.state}
        if action == "gui_screenshot":
            scale = min(1, int(args.get("max_width", self.width)) / self.width, int(args.get("max_height", self.height)) / self.height)
            size = (max(1, round(self.width * scale)), max(1, round(self.height * scale)))
            image = self.render().resize(size, Image.Resampling.LANCZOS)
            encoded = io.BytesIO()
            image.save(encoded, format="PNG")
            data_url = "data:image/png;base64," + base64.b64encode(encoded.getvalue()).decode("ascii")
            digest = hashlib.sha256(data_url.encode("ascii")).hexdigest()
            self.observations[digest] = self.state
            self.last_size = size
            image.save(self.report_dir / f"{len(self.events):02d}-{self.state}.png")
            event.update(width=size[0], height=size[1], state_after=self.state)
            self.events.append(event)
            return {"ok": True, "output": {"data_url": data_url, "width": size[0], "height": size[1], "screen_width": self.width, "screen_height": self.height}}
        if action in {"gui_click", "gui_move", "gui_drag"}:
            if args.get("screen_width") != self.width or args.get("screen_height") != self.height:
                raise AssertionError("Candidate did not forward screenshot geometry")
            event.update({key: args[key] for key in ("x", "y", "start_x", "start_y") if key in args})
        hit = None
        if action == "gui_click" and args.get("button", "left") == "left":
            x, y = args["x"], args["y"]
            if self.state == "desktop" and self.contains(self.vim_rect, x, y):
                hit, self.state = "Vim", "white-editor"
            elif self.state != "desktop" and self.contains(self.black_rect, x, y):
                hit, self.state = "Black", "black-editor"
        event.update(hit=hit, state_after=self.state)
        self.events.append(event)
        # Unsupported navigation is a real failure rather than a hidden shortcut.
        if action not in {"gui_click", "gui_move"}:
            return {"ok": False, "error": "This synthetic application supports its visible buttons only"}
        return {"ok": True, "output": {}}


class UsageResponse:
    """Observe numeric SSE usage while retaining the real hub HTTP response."""
    def __init__(self, response, usage):
        self.response, self.usage = response, usage

    def __getattr__(self, name):
        return getattr(self.response, name)

    def __enter__(self):
        self.response.__enter__()
        return self

    def __exit__(self, *args):
        return self.response.__exit__(*args)

    def __iter__(self):
        for raw in self.response:
            if raw.startswith(b"data:"):
                try:
                    value = json.loads(raw[5:]).get("usage") or {}
                    for field in ("prompt_tokens", "completion_tokens", "total_tokens"):
                        if type(value.get(field)) is int:
                            self.usage[field] = value[field]
                    details = value.get("completion_tokens_details") or {}
                    if type(details.get("reasoning_tokens")) is int:
                        self.usage["reasoning_tokens"] = details["reasoning_tokens"]
                except (ValueError, TypeError, AttributeError):
                    pass
            yield raw


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--self-test", action="store_true", help="Scripted model, no network")
    mode.add_argument("--live", action="store_true", help="Real Mac model with synthetic input/output")
    args = parser.parse_args()
    run_id = ("live-" if args.live else "self-test-") + time.strftime("%Y%m%d-%H%M%S-") + uuid.uuid4().hex[:8]
    report_dir = ROOT / "reports" / "acceptance-data" / run_id
    report_dir.mkdir(parents=True, exist_ok=False)
    os.environ["BLACKFOX_DATA"] = str(report_dir / "hub-data")
    sys.path.insert(0, str(ROOT))
    # A first import can create isolated credentials; never print initialization.
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        import hub_server as h

    model_cfg = {"name": "Qwen synthetic acceptance", "model": "scripted-self-test", "enabled": True, "vision": True, "exec_enabled": False}
    if args.live:
        live_config = json.loads((ROOT / ".." / ".." / ".." / "data" / "config.json").resolve().read_text(encoding="utf-8"))
        source = live_config["nodes"]["macbook"]
        model_cfg.update(endpoint=source["endpoint"], model=source["model"], timeout_s=90)
        del source, live_config
    h.config.nodes = {
        MODEL_NODE: model_cfg,
        GUI_NODE: {"name": "Synthetic desktop", "enabled": True, "vision": False, "gui_enabled": True, "exec_enabled": False},
    }
    h.config.settings["tools"] = {"max_steps": 6, "max_fail_streak": 2, "gui_approve": "auto"}
    store = MemoryThreads()
    store.add_message(THREAD_ID, {"role": "user", "task_id": TASK_ID, "content": TASK})
    h.threads = store
    h.security.audit = lambda *a, **kw: None
    desktop = SyntheticDesktop(report_dir)
    h.node_exec = desktop.execute
    original_query, original_open = h.query_llm, h.node_urlopen
    queries, wire_usage = [], []

    def observed_open(request, *a, **kw):
        if not args.live or request.full_url != model_cfg["endpoint"] or request.get_method() != "POST":
            raise AssertionError("Unexpected network access rejected")
        usage = {}
        wire_usage.append(usage)
        return UsageResponse(original_open(request, *a, **kw), usage)

    h.node_urlopen = observed_open

    def observed_query(node, messages, opts, **kwargs):
        assert node == MODEL_NODE
        if len(queries) >= 9:
            return {"error": "Acceptance inference limit reached", "content": ""}
        states = []
        for message in messages:
            if isinstance(message.get("content"), list):
                for item in message["content"]:
                    if item.get("type") == "image_url":
                        digest = hashlib.sha256(item["image_url"]["url"].encode("ascii")).hexdigest()
                        states.append(desktop.observations[digest])
        assert states, "First and subsequent model calls must carry an actual synthetic screenshot"
        assert any(m.get("role") == "system" and "[BLACKFOX_GUI_FAST_V1]" in m.get("content", "").splitlines() for m in messages)
        record = {"index": len(queries) + 1, "observed_states": states}
        queries.append(record)
        t0, usage_start = time.monotonic(), len(wire_usage)
        if args.live:
            result = original_query(node, messages, opts, **kwargs)
        else:
            if desktop.state == "desktop":
                rect = desktop.vim_rect
            elif desktop.state == "white-editor":
                rect = desktop.black_rect
            else:
                rect = None
            if rect:
                x = round((rect[0] + rect[2]) / 2 * (desktop.last_size[0] - 1) / (desktop.width - 1))
                y = round((rect[1] + rect[3]) / 2 * (desktop.last_size[1] - 1) / (desktop.height - 1))
                content = '```gui\n' + json.dumps({"action": "click", "args": {"x": x, "y": y}}) + '\n```'
            else:
                content = "Vim открыт, фон редактора чёрный. Результат проверен на снимке."
            result = {"content": content, "model": model_cfg["model"], "tokens": 10, "latency_ms": 1}
        record.update(elapsed_ms=round((time.monotonic() - t0) * 1000), reasoning_chars=len(result.get("reasoning") or ""),
                      has_error=bool(result.get("error")), protocol_error=bool(result.get("protocol_error")),
                      finish_reason=result.get("finish_reason"), truncated=bool(result.get("truncated")),
                      latency_ms=result.get("latency_ms"), first_token_ms=result.get("first_token_ms"),
                      output_tokens=result.get("tokens"), usage=wire_usage[usage_start:])
        # Store executable geometry, never a model's internal reasoning or endpoint.
        calls = h.parse_gui_calls(result.get("content") or "")
        record["requested_actions"] = [{"action": c["action"], "args": {k: v for k, v in (c.get("args") or {}).items() if k in {"x", "y", "start_x", "start_y", "button", "clicks"}}} for c in calls]
        return result

    h.query_llm = observed_query
    runner = h.TaskRunner()
    cancel = threading.Event()
    timer = threading.Timer(300, cancel.set)
    timer.daemon = True
    legacy = {"mode": "single", "responses": []}
    started = time.monotonic()
    timer.start()
    runner._worker(TASK_ID, THREAD_ID, {"stages": [{"name": "GUI", "nodes": [{"key": MODEL_NODE}]}]}, TASK,
                   {"_gui": True, "_gui_node": GUI_NODE, "_tools": False, "temperature": 0, "max_tokens": 384,
                    "stream": True, "_include_usage": True, "_request_timeout_s": 90, "history_turns": 0},
                   {}, True, cancel, legacy)
    timer.cancel()
    response = (legacy["responses"] or [{}])[-1]
    content = response.get("content") or ""
    checks = {
        "initial_screenshot_before_model": bool(desktop.events) and desktop.events[0]["action"] == "gui_screenshot" and bool(queries) and queries[0]["observed_states"] == ["desktop"],
        "vim_clicked": any(e.get("hit") == "Vim" for e in desktop.events),
        "black_clicked": any(e.get("hit") == "Black" for e in desktop.events),
        "final_state_black": desktop.state == "black-editor",
        "black_seen_before_final_answer": bool(queries) and queries[-1]["observed_states"] == ["black-editor"],
        "final_answer_without_tools": bool(content.strip()) and not h.parse_gui_calls(content) and not h.parse_tool_calls(content),
        "no_final_error": not response.get("error") and not response.get("execution_stopped") and not cancel.is_set(),
        "worker_completed": legacy["status"] == "completed",
        "coordinate_scaling_observed": bool(queries) and all(e.get("width") == 1280 and e.get("height") == 720 for e in desktop.events if e["action"] == "gui_screenshot"),
    }
    report = {"mode": "live-model-synthetic-desktop" if args.live else "scripted-harness-self-test", "run_id": run_id,
              "physical_input": False, "max_steps": 6, "passed": all(checks.values()), "checks": checks,
              "elapsed_ms": round((time.monotonic() - started) * 1000), "events": desktop.events,
              "model_calls": queries, "final_response_chars": len(content), "final_has_error": bool(response.get("error")),
              "final_execution_stopped": response.get("execution_stopped"), "worker_status": legacy["status"]}
    path = report_dir / "result.json"
    path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({"passed": report["passed"], "checks": checks, "elapsed_ms": report["elapsed_ms"], "model_calls": len(queries), "report": str(path)}, ensure_ascii=False))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
