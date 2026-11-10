import json
import os
import shutil
import subprocess
import sys
import threading
import time

import pytest

import process_tree


def run(code, tmp_path, **kwargs):
    return process_tree.run([sys.executable, '-I', '-c', code], tmp_path, dict(os.environ), kwargs.pop('timeout', 8), **kwargs)


def test_output_is_bounded_without_line_breaks(tmp_path):
    r = run('import sys; sys.stdout.write("x"*1000000)', tmp_path, max_output=1234)
    assert r['exit_code'] == 0 and r['output_truncated']
    assert len(r['output']) == 1234 and (r['tree_stopped'] if os.name == 'nt' else r['process_group_stopped'])


def test_cancel_and_timeout_reap_child(tmp_path):
    code = 'import subprocess,sys,time; p=subprocess.Popen([sys.executable,"-c","import time; time.sleep(90)"]); print(p.pid,flush=True); time.sleep(90)'
    r = run(code, tmp_path, timeout=1)
    assert r['timed_out'] and (r['tree_stopped'] if os.name == 'nt' else r['process_group_stopped'])
    pid = int(r['output'].strip())
    if os.name == 'nt':
        import ctypes as c
        handle = c.windll.kernel32.OpenProcess(0x00100000, False, pid)
        if handle:
            try:
                assert c.windll.kernel32.WaitForSingleObject(handle, 3000) == 0
            finally:
                c.windll.kernel32.CloseHandle(handle)
    else:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            pass
        else:
            assert open('/proc/%d/stat' % pid).read().split()[2] == 'Z'
    cancel = threading.Event(); cancel.set()
    assert run('import time;time.sleep(90)', tmp_path, cancel=cancel)['cancelled']


def test_project_modules_cannot_hijack_trusted_wrapper(tmp_path):
    (tmp_path / 'subprocess.py').write_text('raise Exception("hijacked")')
    r = run('print("ok")', tmp_path)
    assert r['exit_code'] == 0 and r['output'].strip() == 'ok'


def planted(folder, name):
    """Настоящая программа под чужим именем: её запуск виден по пустому выводу."""
    shutil.copy(os.path.join(os.environ['SystemRoot'], 'System32', 'hostname.exe'), folder / name)


def clean_env(**extra):
    return dict({k: v for k, v in os.environ.items() if k.upper() != 'NODEFAULTCURRENTDIRECTORYINEXEPATH'}, **extra)


@pytest.mark.skipif(os.name != 'nt', reason='CreateProcess')
def test_program_in_command_folder_does_not_replace_the_real_one(tmp_path):
    planted(tmp_path, 'powershell.exe')
    r = process_tree.run(['powershell', '-NoProfile', '-NonInteractive', '-Command', 'Write-Output REAL_POWERSHELL'], tmp_path, clean_env(), 30)
    assert r['exit_code'] == 0 and 'REAL_POWERSHELL' in r['output']


@pytest.mark.skipif(os.name != 'nt', reason='CreateProcess')
def test_relative_path_entry_does_not_reach_command_folder(tmp_path):
    planted(tmp_path, 'bf-planted.exe')
    r = process_tree.run(['bf-planted'], tmp_path, clean_env(PATH='.;' + os.environ['PATH']), 8)
    assert r['exit_code'] == 127 and 'bf-planted' in r['output']


def test_program_is_resolved_before_the_wrapper_starts(tmp_path):
    assert os.path.isabs(process_tree.resolve('python' if shutil.which('python') else 'sh', tmp_path, dict(os.environ)))
    assert process_tree.resolve(sys.executable, tmp_path, {}) == sys.executable
    assert process_tree.resolve('bf-нет-такой-программы', tmp_path, dict(os.environ)) is None


def test_command_inherits_no_current_folder_search(tmp_path):
    r = process_tree.run([sys.executable, '-I', '-c', 'import os; print(os.environ.get("NoDefaultCurrentDirectoryInExePath"))'], tmp_path, clean_env(), 8)
    assert r['output'].strip() == '1'
