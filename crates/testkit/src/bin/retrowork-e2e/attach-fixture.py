"""A live target that grants tracing only to the test runner and its children."""

import ctypes
import os
from pathlib import Path
import time

libc = ctypes.CDLL(None, use_errno=True)


def prctl(option, argument):
    if libc.prctl(option, argument, 0, 0, 0) != 0:
        errno = ctypes.get_errno()
        raise OSError(errno, os.strerror(errno))


prctl(15, ctypes.c_char_p(b"retrowork-dap"))  # PR_SET_NAME
prctl(4, 0)  # PR_SET_DUMPABLE
Path("attach-pid").write_text(str(os.getpid()))
Path("attach-enabled").write_text("")
for tick in range(6000):
    if Path("allow-test-attach").exists():
        prctl(4, 1)  # PR_SET_DUMPABLE
        prctl(0x59616D61, int(os.environ["RETROWORK_ATTACH_TRACER"]))  # PR_SET_PTRACER
        Path("allow-test-attach").rename("attach-enabled")
    Path("heartbeat-next").write_text(str(tick))
    Path("heartbeat-next").replace("attach-heartbeat")
    time.sleep(0.1)
