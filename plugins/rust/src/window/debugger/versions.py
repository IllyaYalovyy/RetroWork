# What older versions of GDB do in another way. Containers and other computers have
# the one of their system.

import re

import gdb
from gdb.dap import varref
from gdb.dap.server import _commands as requests

VERSION = int(re.search(r"\d+", gdb.VERSION)[0])


def fetch_known(self, start, count):
    """Lists the values below another one. GDB 16 fails when it is asked for more
    than there are."""
    return fetch_children(self, start, min(count, self.child_count() - start))


def wait(**program):
    """Keeps back the program, which GDB 15 starts before it has its breakpoints."""
    waiting.append(program)


def start(**_):
    if waiting:
        launch(**waiting.pop())


if VERSION < 17:
    # Only a shell can give the program an argument with a space in it.
    gdb.execute("set startup-with-shell on")
    fetch_children = varref.BaseReference.fetch_children
    varref.BaseReference.fetch_children = fetch_known

if VERSION < 16:
    launch, waiting = requests["launch"], []
    requests.update(launch=wait, configurationDone=start)
    # GDB 15 refuses these while the program runs, although it can do them.
    for name in ("setBreakpoints", "setFunctionBreakpoints"):
        requests[name] = requests[name].__wrapped__
