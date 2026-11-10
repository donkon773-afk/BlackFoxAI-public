from pathlib import Path
import pytest
import blackfox_mcp as mcp
import hub_server as hub


def test_hub_edit_is_explicit_scope():
    assert "hub_edit" in mcp.KNOWN_SCOPES
    assert {t["name"] for t in mcp.TOOLS if t["scope"] == "hub_edit"} == {"hub_read_file", "hub_edit_file", "hub_write_file"}
    assert all(t["scope"] != "code" for t in mcp.HUB_EDIT_TOOLS)


def test_direct_edit_hash_and_boundaries(tmp_path, monkeypatch):
    monkeypatch.setattr(hub, "BASE_DIR", tmp_path)
    monkeypatch.setattr(hub, "danger_gate", lambda ctx: None)
    monkeypatch.setattr(hub.security, "audit", lambda *args: None)
    (tmp_path / "web").mkdir()
    path = tmp_path / "web" / "app.js"
    path.write_text("old", encoding="utf-8")
    read = hub._mcp_hub_edit("read", path="web/app.js")
    assert read["content"] == "old"
    hub._mcp_hub_edit("edit", path="web/app.js", old="old", new="new", sha256=read["sha256"])
    assert path.read_text(encoding="utf-8") == "new"
    with pytest.raises(mcp.ToolError, match="изменился"):
        hub._mcp_hub_edit("write", path="web/app.js", content="lost", sha256=read["sha256"])
    with pytest.raises(mcp.ToolError):
        hub._mcp_hub_edit("read", path="data/config.json")
    with pytest.raises(mcp.ToolError):
        hub._mcp_hub_edit("write", path="web/.env", content="x", sha256="")
    with pytest.raises(mcp.ToolError):
        hub._mcp_hub_edit("read", path="web/../hub_server.py")
    monkeypatch.setattr(hub, "danger_gate", lambda ctx: (423, {"error": "stopped"}))
    with pytest.raises(mcp.ToolError, match="stopped"):
        hub._mcp_hub_edit("write", path="web/new.js", content="x", sha256="")


def test_gateway_enforces_scope_and_reaches_provider(tmp_path, monkeypatch):
    monkeypatch.setattr(hub, "BASE_DIR", tmp_path)
    (tmp_path / "web").mkdir()
    (tmp_path / "web" / "a.js").write_text("hello", encoding="utf-8")
    store = mcp.TokenStore(tmp_path / "tokens.json")
    gateway = mcp.Gateway(store, {"hub_edit": hub._mcp_hub_edit}, lambda: {"enabled": True}, lambda *a: None)
    params = {"name": "hub_read_file", "arguments": {"path": "web/a.js"}}
    assert "error" in gateway._tools_call(params, {"name": "old"}, "127.0.0.1", {"code"})
    result = gateway._tools_call(params, {"name": "Mistral"}, "127.0.0.1", {"hub_edit"})
    assert result["result"]["structuredContent"]["content"] == "hello"


def test_running_copy_mcp(hub):
    from test_code_mcp import mcp as call
    admin = hub["admin"]
    admin.call("/api/mcp/admin", {"action": "enable"})
    st, record = admin.call("/api/mcp/admin", {"action": "issue", "name": "Mistral-test", "scopes": ["hub_edit"]})
    assert st == 200
    tok = record["token"]
    testfile = Path(__file__).resolve().parent.parent / "mistral_integration_tmp.py"
    assert not testfile.exists()
    try:
        err, data, msg = call(hub, tok, "hub_write_file", path=testfile.name, content="one", sha256="")
        assert not err, msg
        err, data, msg = call(hub, tok, "hub_read_file", path=testfile.name)
        assert not err and data["content"] == "one", msg
        err, data, msg = call(hub, tok, "hub_edit_file", path=testfile.name, old="one", new="two", sha256=data["sha256"])
        assert not err and testfile.read_text() == "two", msg
    finally:
        testfile.unlink(missing_ok=True)
        admin.call("/api/mcp/admin", {"action": "revoke", "id": record["record"]["id"]})
        admin.call("/api/mcp/admin", {"action": "disable"})
