"""Bounded command output and owned process-tree cleanup, without a sandbox claim.

Windows Job Objects: https://learn.microsoft.com/windows/win32/procthread/job-objects
The trusted wrapper waits for its job assignment before launching project code.
"""
import os
import signal
import subprocess
import sys
import threading
import time


class Job:
    def __init__(self, proc):
        import ctypes as c
        from ctypes import wintypes as w
        class Basic(c.Structure):
            _fields_ = [('process_time', c.c_longlong), ('job_time', c.c_longlong), ('flags', w.DWORD),
                        ('min_ws', c.c_size_t), ('max_ws', c.c_size_t), ('active', w.DWORD),
                        ('affinity', c.c_size_t), ('priority', w.DWORD), ('scheduling', w.DWORD)]
        class IO(c.Structure):
            _fields_ = [(name, c.c_ulonglong) for name in ('read_ops', 'write_ops', 'other_ops', 'read_bytes', 'write_bytes', 'other_bytes')]
        class Extended(c.Structure):
            _fields_ = [('basic', Basic), ('io', IO), ('process_memory', c.c_size_t), ('job_memory', c.c_size_t),
                        ('peak_process', c.c_size_t), ('peak_job', c.c_size_t)]
        self.kernel = c.WinDLL('kernel32', use_last_error=True)
        self.kernel.CreateJobObjectW.argtypes = [c.c_void_p, w.LPCWSTR]
        self.kernel.CreateJobObjectW.restype = w.HANDLE
        self.kernel.SetInformationJobObject.argtypes = [w.HANDLE, c.c_int, c.c_void_p, w.DWORD]
        self.kernel.AssignProcessToJobObject.argtypes = [w.HANDLE, w.HANDLE]
        self.kernel.CloseHandle.argtypes = [w.HANDLE]
        self.handle = self.kernel.CreateJobObjectW(None, None)
        if not self.handle:
            raise OSError(c.get_last_error(), 'CreateJobObjectW')
        info = Extended()
        info.basic.flags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, no breakaway
        if not self.kernel.SetInformationJobObject(self.handle, 9, c.byref(info), c.sizeof(info)) or not self.kernel.AssignProcessToJobObject(self.handle, int(proc._handle)):
            error = c.get_last_error()
            self.close()
            raise OSError(error, 'Cannot contain command process tree')

    def close(self):
        if self.handle:
            self.kernel.CloseHandle(self.handle)
            self.handle = None


def resolve(name, cwd, env):
    """Absolute path of a program, or None. The wrapper runs inside the command folder, where CreateProcess
    (and a relative PATH entry) would find a planted file first, so the name is settled here and that folder is never searched."""
    name = os.fspath(name)
    if os.path.isabs(name):
        return name
    if os.path.dirname(name):                   # an explicit relative path is the caller's choice
        return os.path.abspath(os.path.join(str(cwd), name))
    windows = os.name == 'nt'
    folders = next((v for k, v in env.items() if (k.upper() if windows else k) == 'PATH'), '').split(os.pathsep)
    names = [name]
    if windows:                                 # the same order as CreateProcess, without the current folder
        root = os.environ.get('SystemRoot') or env.get('SystemRoot') or ''
        folders = [os.path.join(root, 'System32'), root] + folders
        names = [name] if os.path.splitext(name)[1] else [name + '.exe']
    for folder in folders:
        folder = folder.strip().strip('"')
        for candidate in names:
            full = os.path.join(folder, candidate)
            if os.path.isabs(folder) and os.path.isfile(full) and (windows or os.access(full, os.X_OK)):
                return full
    return None


def run(argv, cwd, env, timeout, cancel=None, max_output=20000):
    start = time.monotonic()
    if cancel and cancel.is_set():
        return {'exit_code': -1, 'output': '', 'output_truncated': False, 'duration_ms': 0,
                'timed_out': False, 'cancelled': True, 'tree_stopped': True}
    # cmd.exe and other children of the command honour this too: they must not run files from the folder either.
    env = dict(os.environ if env is None else env, NoDefaultCurrentDirectoryInExePath='1')
    program = resolve(argv[0], cwd, env)
    if program is None:
        return {'exit_code': 127, 'output': 'command not found: %s' % argv[0], 'output_truncated': False, 'duration_ms': 0,
                'timed_out': False, 'cancelled': False, 'tree_stopped': True}
    # A single byte is the start permit; EOF must not execute the command.
    wrapper = 'import subprocess,sys; permit=sys.stdin.buffer.read(1); sys.exit(subprocess.call(sys.argv[1:],stdin=subprocess.DEVNULL) if permit==b"1" else 125)'
    proc = subprocess.Popen([sys.executable, '-I', '-u', '-c', wrapper, program, *argv[1:]], cwd=str(cwd), env=env,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0), start_new_session=os.name != 'nt')
    job = None
    tail, total = bytearray(), [0]
    def pump():
        while True:
            chunk = proc.stdout.read1(4096)
            if not chunk:
                return
            total[0] += len(chunk)
            tail.extend(chunk)
            if len(tail) > max_output * 4:
                del tail[:len(tail) - max_output * 4]
    def stop():
        if job:
            job.close()
        elif os.name != 'nt':
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        elif proc.poll() is None:
            proc.kill()
    try:
        if os.name == 'nt':
            job = Job(proc)
        proc.stdin.write(b'1')
        proc.stdin.close()
        reader = threading.Thread(target=pump, daemon=True, name='code-command-output')
        reader.start()
        timed_out = cancelled = False
        while proc.poll() is None:
            timed_out = time.monotonic() - start >= timeout
            cancelled = bool(cancel and cancel.is_set())
            if timed_out or cancelled:
                stop()
                break
            time.sleep(.05)
        proc.wait(timeout=10)
        stop()  # Also close descendants which outlived a successful shell.
        reader.join(5)
        if reader.is_alive():
            raise RuntimeError('Command output stream did not close after process-tree cleanup')
        output = tail.decode('utf-8', 'replace')
        truncated = len(output) > max_output or total[0] > len(tail)
        return {'exit_code': proc.returncode, 'output': ('…' + output[-(max_output-1):]) if truncated else output, 'output_truncated': truncated,
                'duration_ms': round((time.monotonic() - start) * 1000), 'timed_out': timed_out,
                'cancelled': cancelled, 'tree_stopped': True if os.name == 'nt' else None,
                'process_group_stopped': os.name != 'nt'}
    finally:
        stop()
        if proc.poll() is None:
            proc.wait(timeout=10)
        proc.stdout.close()
        if not proc.stdin.closed:
            proc.stdin.close()
