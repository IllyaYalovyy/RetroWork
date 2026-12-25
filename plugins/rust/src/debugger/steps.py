# How GDB goes through a Rust program.
#
# A line with a loop or a `println!` has several places where a breakpoint stops.
# While the program is on that line, only the first one counts. Steps stay out of
# the standard library. When a step leaves a function that a library has called,
# such as a closure, it goes on to the next closure or to the project's call of
# the library.

import os
import re
import string
from contextlib import contextmanager

import gdb
from gdb.dap import breakpoint, events, next as requests

# The project. GDB was started in its folder.
ROOT = os.path.join(os.path.realpath(os.getcwd()), "")
# What GDB calls the stop at the end of a command.
ENDS = ("end-stepping-range", "function-finished")

execute = requests.exec_and_expect_stop
report = events._on_stop
expect_stop = events.expect_stop
quietly = breakpoint.suppress_new_breakpoint_event

# The commands that are left of what the user has asked for.
commands = None
# Whether the program was stopped by something else than a step or a breakpoint
# in a line. The IDE shows where the project is then, not the library.
surprised = False


def go(name):
    """The commands of GDB for `name`, which is `next`, `step`, `finish` or
    `continue`. Each one starts when the one before has come to its end."""
    steps = name in ("next", "step")
    if steps and surprised:
        yield from to_project([])
    frame = gdb.newest_frame()
    own, function = is_own(frame), frame.function()
    with one_stop_in_line(frame) as others:
        if steps:
            gdb.execute("skip enable" if own else "skip disable", to_string=True)
            with stops_in(closures(frame) if own and name == "step" else []):
                line, seen = frame.find_sal().line, set()
                # GDB can stop at each part of a line. When the program comes
                # to the same part again, a loop has brought it back.
                while (
                    gdb.newest_frame() == frame
                    and frame.find_sal().line == line
                    and frame.pc() not in seen
                ):
                    seen.add(frame.pc())
                    yield name
        elif others:
            yield "next"
    if name == "continue":
        yield name
    elif frame.is_valid():
        if name == "finish":
            yield from leave(frame) if own else [name]
    elif own:
        caller = own_caller(gdb.newest_frame())
        yield from to_project([function, *(closures(caller) if caller else [])] if steps else [])


def to_project(functions):
    """Lets the program go on until it is in the project, or enters one of
    `functions`."""
    while not is_own(gdb.newest_frame()):
        with stops_in(functions):
            yield from leave(gdb.newest_frame())


def leave(frame):
    """Lets `frame` return, and the library functions that have called it."""
    while (caller := frame.older()) and not is_own(caller):
        frame = caller
    if caller:
        frame.select()
    yield "finish" if caller else "continue"


def own_caller(frame):
    """The nearest function of the project that has led to `frame`."""
    while frame and not is_own(frame):
        frame = frame.older()
    return frame


def is_own(frame):
    """Whether `frame` is in the project."""
    source = frame.find_sal().symtab
    return source is not None and os.path.realpath(source.fullname()).startswith(ROOT)


def closures(frame):
    """The closures and async blocks in the function of `frame`. The function
    `shop::Store<f64>::best<f64>` has `shop::{impl#1}::best::{closure#0}<f64>`."""
    function = frame.function()
    name, count = function.name.replace("->", ""), 1
    while count:
        name, count = re.subn("<[^<>]*>", "", name)
    path, _, last = name.rpartition("::")
    generics = function.name.rpartition(f"::{last}")[2]
    if method := IN_TYPE.match(function.linkage_name or ""):
        path = f"{path.rpartition('::')[0]}::{{impl#{number_of(method[1])}}}"
    found, missing = [], 0
    while missing < 2:
        number = len(found) + missing
        for kind in ("closure", "async_block"):
            inner = f"{path}::{last}::{{{kind}#{number}}}{generics}"
            if closure := gdb.lookup_static_symbol(inner):
                found.append(closure)
                break
        else:
            missing += 1
    return found


# The mangled name of a function in the `impl` block of a type, with its number.
IN_TYPE = re.compile("_RI?NvM(?:s([0-9a-zA-Z]*)_)?")
DIGITS = string.digits + string.ascii_letters


def number_of(digits):
    """The number that a mangled name has as `digits`, which can be missing."""
    if not digits:
        return 0 if digits is None else 1
    number = 0
    for digit in digits:
        number = number * 62 + DIGITS.index(digit)
    return number + 2


@contextmanager
def stops_in(functions):
    """Lets the current thread stop where it enters one of `functions`."""
    with quietly():
        entries = [gdb.Breakpoint(function=f.linkage_name, internal=True) for f in functions]
        for entry in entries:
            entry.thread = gdb.selected_thread().global_num
    try:
        yield
    finally:
        with quietly():
            for entry in entries:
                entry.delete()


@contextmanager
def one_stop_in_line(frame):
    """Keeps breakpoints from stopping the program again in the line of `frame`.
    Gives the addresses where they would."""
    line, function = frame.find_sal().line, frame.function()
    others = {
        place.address
        for place in places()
        if function is not None
        and place.function == function.linkage_name
        and place.source is not None
        and place.source[1] == line
        and place.address != frame.pc()
    }
    switch(others, False)
    try:
        yield others
    finally:
        switch(others, True)


def places():
    """All places where breakpoints stop the program."""
    for stop in gdb.breakpoints():
        yield from stop.locations or ()


def switch(addresses, on):
    with quietly():
        for place in places():
            if place.address in addresses:
                place.enabled = on


def run(command, *options):
    """Starts what the user has asked for with a GDB command."""
    global commands
    name = command.removesuffix(" &")
    if name not in ("next", "step", "finish", "continue"):
        return execute(command, *options)
    commands = go(name)
    try:
        start_next()
    except Exception:
        # GDB does it in its own way, or says why it cannot.
        end()
        execute(command, *options)


def start_next():
    """Starts the next command, and tells whether there is one."""
    command = next(commands, None)
    if command is not None:
        execute(f"{command} &")
    return command is not None


def end():
    global commands
    if commands is not None:
        commands.close()
        commands = None


def on_stop(event):
    """Reports a stop to the IDE, unless the program goes on."""
    if commands is None:
        tell(event)
    else:
        # GDB cannot start a command while it handles a stop.
        gdb.post_event(lambda: go_on(event))


def go_on(event):
    try:
        if reason(event) in ENDS and start_next():
            return
    except Exception:
        # The program stays where it is.
        pass
    tell(event)
    end()


def tell(event):
    global surprised
    stops = getattr(event, "breakpoints", [])
    surprised = reason(event) not in ENDS and not any(
        (stop.location or "").startswith("-source") or not stop.visible for stop in stops
    )
    if stops and not any(stop.visible for stop in stops):
        expect_stop("step")
    report(event)


def reason(event):
    return getattr(event, "details", {}).get("reason")


gdb.execute("skip -rfunction ^(std|core|alloc|hashbrown|proc_macro|test)::", to_string=True)
requests.exec_and_expect_stop = run
gdb.events.stop.disconnect(report)
gdb.events.stop.connect(on_stop)
