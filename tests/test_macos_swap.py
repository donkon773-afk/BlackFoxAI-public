"""macOS swap reporting: units, genuine zero, missing data, both RAM backends."""
from types import SimpleNamespace

import pytest

import node_agent


@pytest.mark.parametrize("output,used,total", [
    ("total = 4096.00M  used = 1536.00M  free = 2560.00M (encrypted)", 1536 * 1024 ** 2, 4 * 1024 ** 3),
    ("total = 0.00M used = 0.00M free = 0.00M", 0, 0),
    ("total = 2G used = 512K free = 2G", 512 * 1024, 2 * 1024 ** 3),
])
def test_swap_units_and_zero(monkeypatch, output, used, total):
    def check_output(cmd, **kwargs):
        assert cmd == ["sysctl", "-n", "vm.swapusage"]
        assert kwargs["timeout"] == 2
        return output
    monkeypatch.setattr(node_agent.subprocess, "check_output", check_output)
    result = node_agent._sample_macos_swap()
    assert result["used_bytes"] == used
    assert result["total_bytes"] == total
    assert result["percent"] == (round(used / total * 100, 1) if total else 0)


@pytest.mark.parametrize("output", ["", "total = 1M", "total = 1M used = 2M", "total = 2X used = 1X"])
def test_swap_missing_or_invalid_is_not_zero(monkeypatch, output):
    monkeypatch.setattr(node_agent.subprocess, "check_output", lambda *a, **k: output)
    assert node_agent._sample_macos_swap() is None


def test_swap_failure_is_not_zero(monkeypatch):
    def unavailable(*a, **kw):
        raise OSError("sysctl unavailable")
    monkeypatch.setattr(node_agent.subprocess, "check_output", unavailable)
    assert node_agent._sample_macos_swap() is None


@pytest.mark.parametrize("with_psutil", [False, True])
def test_mac_ram_includes_swap_for_both_backends(monkeypatch, with_psutil):
    monkeypatch.setattr(node_agent, "SYSTEM", "Darwin")
    monkeypatch.setattr(node_agent, "IS_WIN", False)
    monkeypatch.setattr(node_agent, "psutil", SimpleNamespace(virtual_memory=lambda:
        SimpleNamespace(percent=50, total=24 * 1024 ** 3, available=12 * 1024 ** 3)) if with_psutil else None)
    outputs = {"hw.memsize": str(24 * 1024 ** 3), "vm.swapusage": "total = 2048M used = 512M free = 1536M"}
    monkeypatch.setattr(node_agent.subprocess, "check_output", lambda cmd, **kw:
        "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages active: 100.\nPages wired down: 200.\n" if cmd == ["vm_stat"] else outputs[cmd[-1]])
    result = node_agent.sample_ram()
    assert result["total_gb"] == 24
    assert result["swap"]["used_bytes"] == 512 * 1024 ** 2


def test_non_mac_ram_does_not_probe_mac_swap(monkeypatch):
    monkeypatch.setattr(node_agent, "SYSTEM", "Windows")
    monkeypatch.setattr(node_agent, "_sample_physical_ram", lambda: {"total_gb": 32})
    def unexpected():
        pytest.fail("non-mac node must not run sysctl")
    monkeypatch.setattr(node_agent, "_sample_macos_swap", unexpected)
    monkeypatch.setattr(node_agent, "_sample_windows_swap", lambda: {"used_bytes": 0, "total_bytes": 0})
    assert node_agent.sample_ram() == {"total_gb": 32, "swap": {"used_bytes": 0, "total_bytes": 0}}


@pytest.mark.parametrize("text,used,total", [
    ("SwapTotal: 4194304 kB\nSwapFree: 3145728 kB\n", 1024 ** 3, 4 * 1024 ** 3),
    ("SwapTotal: 0 kB\nSwapFree: 0 kB\n", 0, 0),
])
def test_linux_swap(monkeypatch, text, used, total):
    import io
    monkeypatch.setattr(node_agent, "SYSTEM", "Linux")
    monkeypatch.setattr("builtins.open", lambda *a, **k: io.StringIO(text))
    result = node_agent.sample_swap()
    assert result["used_bytes"] == used
    assert result["total_bytes"] == total


@pytest.mark.parametrize("text", ["SwapTotal: 100 kB\n", "SwapTotal: 1 kB\nSwapFree: 2 kB\n"])
def test_linux_invalid_swap_is_unavailable(monkeypatch, text):
    import io
    monkeypatch.setattr(node_agent, "SYSTEM", "Linux")
    monkeypatch.setattr("builtins.open", lambda *a, **k: io.StringIO(text))
    assert node_agent.sample_swap() is None


@pytest.mark.skipif(node_agent.SYSTEM != "Windows", reason="Windows API live check")
def test_windows_pagefile_real_api():
    result = node_agent.sample_swap()
    assert result is not None
    assert 0 <= result["used_bytes"] <= result["total_bytes"]
    assert result["source"] == "Windows EnumPageFilesW"


def test_windows_sums_pagefiles_instead_of_commit(monkeypatch):
    import ctypes

    class Function:
        def __init__(self, fn):
            self.fn = fn
        def __call__(self, *args):
            return self.fn(*args)

    def perf(info, size):
        info._obj.PageSize = 4096
        info._obj.CommitTotal = 9999999  # must never be treated as disk swap
        return True

    def enumerate_files(callback, context):
        info_type = callback._argtypes_[1]._type_
        for used, total in ((25, 100), (75, 200)):
            info = info_type()
            info.TotalInUse, info.TotalSize = used, total
            assert callback(context, ctypes.byref(info), "test-pagefile.sys")
        return True

    monkeypatch.setattr(ctypes, "WINFUNCTYPE", ctypes.CFUNCTYPE, raising=False)
    monkeypatch.setattr(ctypes, "WinDLL", lambda *a, **k: SimpleNamespace(
        GetPerformanceInfo=Function(perf), EnumPageFilesW=Function(enumerate_files)), raising=False)
    assert node_agent._sample_windows_swap() == {
        "used_bytes": 100 * 4096, "total_bytes": 300 * 4096,
        "percent": 33.3, "source": "Windows EnumPageFilesW"}
