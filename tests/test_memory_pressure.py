import subprocess

import pytest

import node_agent


@pytest.mark.parametrize('raw,status', [('1','normal'), ('2','warning'), ('4','critical'),
    ('0', None), ('3', None), ('8', None), ('invalid', None)])
def test_macos_pressure_flags(monkeypatch, raw, status):
    def read(cmd, **kwargs):
        assert cmd == ['sysctl', '-n', 'kern.memorystatus_vm_pressure_level']
        assert kwargs['timeout'] == 2
        return raw
    monkeypatch.setattr(node_agent.subprocess, 'check_output', read)
    result = node_agent.sample_memory_pressure()
    assert (result['status'] if result else None) == status


@pytest.mark.parametrize('failure', [OSError(), subprocess.TimeoutExpired('sysctl', 2)])
def test_pressure_failure_remains_unknown(monkeypatch, failure):
    def read(*args, **kwargs):
        raise failure
    monkeypatch.setattr(node_agent.subprocess, 'check_output', read)
    assert node_agent.sample_memory_pressure() is None


def test_pressure_attached_only_on_mac(monkeypatch):
    monkeypatch.setattr(node_agent, '_sample_physical_ram', lambda: {'percent':99})
    monkeypatch.setattr(node_agent, 'sample_swap', lambda: None)
    monkeypatch.setattr(node_agent, 'sample_memory_pressure', lambda: {'status':'normal'})
    monkeypatch.setattr(node_agent, 'SYSTEM', 'Darwin')
    assert node_agent.sample_ram()['pressure']['status'] == 'normal'
    monkeypatch.setattr(node_agent, 'SYSTEM', 'Windows')
    assert 'pressure' not in node_agent.sample_ram()
