"""Own and reap a Linux debugger's descendants independently of the IDE."""

import ctypes
import os
import signal
import subprocess
import sys
import time


def stop_and_reap_children(children):
    """Kill direct children, then repeat as their descendants are adopted."""
    while True:
        children.seek(0)
        for child in children.read().split():
            # Only this thread waits on our children, so their PIDs stay
            # reserved even if they exit before the signal.
            try:
                os.kill(int(child), signal.SIGKILL)
            except ProcessLookupError:
                pass
        try:
            while os.waitpid(-1, os.WNOHANG)[0]:
                pass
        except ChildProcessError:
            return
        time.sleep(0.01)


def adapter_exit(adapter):
    """Reap exited children during the session, retaining the adapter's status."""
    while True:
        pid, status = os.waitpid(-1, os.WNOHANG)
        if pid == adapter.pid:
            adapter.returncode = os.waitstatus_to_exitcode(status)
            return adapter.returncode
        if not pid:
            return None


def supervise(parent, status_path, command):
    stopping = False

    def stop(_signal, _frame):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)
    system = ctypes.CDLL(None, use_errno=True)
    set_child_subreaper = 36
    if system.prctl(set_child_subreaper, 1, 0, 0, 0) == -1:
        raise OSError(ctypes.get_errno(), "cannot enable debugger child adoption")
    with open("/proc/thread-self/stat", encoding="ascii") as stat:
        if int(stat.read().split(" ", 1)[0]) != os.getpid():
            raise OSError("debugger supervision requires procfs in its PID namespace")
    with open("/proc/thread-self/children", encoding="ascii") as children:
        if stopping or os.getppid() != parent:
            return
        adapter = subprocess.Popen(command, start_new_session=True)
        try:
            # Only the adapter owns the protocol streams after launch.
            os.close(0)
            os.close(1)
            while True:
                status = adapter_exit(adapter)
                if status is not None:
                    with open(status_path, "w", encoding="ascii") as result:
                        result.write(str(status))
                    return
                if stopping or os.getppid() != parent:
                    return
                time.sleep(0.05)
        finally:
            stop_and_reap_children(children)


try:
    supervise(int(sys.argv[1]), sys.argv[2], sys.argv[3:])
except OSError as error:
    sys.exit(f"cannot run debug adapter: {error}")
