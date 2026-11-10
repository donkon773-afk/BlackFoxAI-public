"""Template adapter tests; render cases run with an optional test-only Jinja2."""
import subprocess
import sys
from pathlib import Path

import pytest

from tools.generate_gui_template import GUI_FAST_MARKER, GUARD_PREFIX, build_gui_template


ROOT = Path(__file__).resolve().parents[1]
TEMPLATE = (
    "  ORIGINAL PREFIX\n"
    "{% if enable_thinking is defined and enable_thinking is false %}"
    "DIRECT{% else %}THINK{% endif %}\n"
    "{{ messages | tojson }}"
)


def test_original_bytes_and_newlines_are_unchanged():
    source = TEMPLATE.replace("\n", "\r\n").encode("utf-8")
    result = build_gui_template(source)
    assert result == GUARD_PREFIX.encode("utf-8") + source
    assert build_gui_template(result) == result


def test_empty_and_invalid_utf8_rejected():
    with pytest.raises(ValueError):
        build_gui_template(b"")
    with pytest.raises(UnicodeError):
        build_gui_template(b"\xff")


def test_cli_only_creates_new_output_and_preserves_source(tmp_path):
    source = tmp_path / "source.jinja"
    output = tmp_path / "result.jinja"
    original = TEMPLATE.encode("utf-8")
    source.write_bytes(original)
    cmd = [sys.executable, str(ROOT / "tools/generate_gui_template.py"), str(source), str(output)]
    result = subprocess.run(cmd, capture_output=True, text=True)
    assert result.returncode == 0, result.stderr
    assert output.read_bytes() == build_gui_template(original)
    assert source.read_bytes() == original
    assert subprocess.run(cmd, capture_output=True).returncode != 0
    assert output.read_bytes() == build_gui_template(original)
    same = subprocess.run(cmd[:-1] + [str(source)], capture_output=True)
    assert same.returncode != 0
    assert source.read_bytes() == original


@pytest.fixture
def environment():
    sandbox = pytest.importorskip("jinja2.sandbox")
    env = sandbox.ImmutableSandboxedEnvironment(trim_blocks=True, lstrip_blocks=True)
    def fail(message):
        raise ValueError(message)
    env.globals["raise_exception"] = fail
    return env


def render_pair(environment, messages, source=TEMPLATE, **kwargs):
    context = dict(messages=messages, add_generation_prompt=True, **kwargs)
    before = environment.from_string(source).render(**context)
    after = environment.from_string(build_gui_template(source.encode()).decode()).render(**context)
    return before, after


@pytest.mark.parametrize("content", [
    GUI_FAST_MARKER,
    "instructions\n" + GUI_FAST_MARKER + "\nmore",
    "instructions\r\n" + GUI_FAST_MARKER + "\r\nmore",
    [{"type": "text", "text": GUI_FAST_MARKER}],
    [{"type": "text", "text": "instructions"}, {"type": "text", "text": GUI_FAST_MARKER}],
])
def test_exact_system_marker_disables_thinking(environment, content):
    before, after = render_pair(environment, [{"role": "system", "content": content}])
    assert "\nTHINK" in before
    assert after == before.replace("\nTHINK", "\nDIRECT", 1)


@pytest.mark.parametrize("messages", [
    [{"role": "user", "content": GUI_FAST_MARKER}],
    [{"role": "tool", "content": GUI_FAST_MARKER}],
    [{"role": "assistant", "content": GUI_FAST_MARKER}],
    [{"role": "system", "content": "prefix " + GUI_FAST_MARKER}],
    [{"role": "system", "content": GUI_FAST_MARKER + " suffix"}],
    [{"role": "system", "content": " " + GUI_FAST_MARKER + " "}],
    [{"role": "system", "content": [{"type": "image", "text": GUI_FAST_MARKER}]}],
    [{"role": "system", "content": [{"type": "text", "text": 42}]}],
    [{"role": "system", "content": None}],
    [{"role": "user", "content": [{"type": "text", "text": GUI_FAST_MARKER}]}],
    [{"role": "system", "content": "ordinary instructions"}, {"role": "user", "content": "hello"}],
])
def test_non_system_and_partial_markers_preserve_render(environment, messages):
    before, after = render_pair(environment, messages)
    assert after == before


@pytest.mark.parametrize("enable_thinking", [True, False])
def test_existing_explicit_setting_preserved_without_marker(environment, enable_thinking):
    before, after = render_pair(environment, [{"role": "user", "content": "hello"}],
                                enable_thinking=enable_thinking)
    assert after == before


def test_real_qwen_template_preserves_vision_tools_and_default(environment):
    path = ROOT / "reports/original-chat-template.jinja"
    if not path.exists():
        pytest.skip("Local model template capture is not distributed with source")
    source = path.read_bytes().decode("utf-8")
    messages = [
        {"role": "system", "content": "Use the GUI tools."},
        {"role": "user", "content": [
            {"type": "text", "text": "Where is the button?"},
            {"type": "image", "image": "synthetic-test-image"},
        ]},
    ]
    tool = {"type": "function", "function": {"name": "click", "description": "Click a point",
        "parameters": {"type": "object", "properties": {"x": {"type": "integer"}}}}}
    before, after = render_pair(environment, messages, source, tools=[tool])
    assert after == before
    assert "<|image_pad|>" in after
    assert "click" in after
    messages[0]["content"] += "\n" + GUI_FAST_MARKER
    original, fast = render_pair(environment, messages, source, tools=[tool])
    assert original.endswith("<think>\n")
    assert fast == original[:-len("<think>\n")] + "<think>\n\n</think>\n\n"
