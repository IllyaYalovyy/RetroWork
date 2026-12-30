# When a breakpoint of the IDE stops a Rust program, and what it writes instead.
#
# A line with a loop or a closure has several places where GDB stops, and it would
# check a condition and count at each of them. Here a line counts once each time
# the program comes to it, and a variable of a closure can be named although the
# line has another place before it.

import re

import gdb
from gdb.dap import breakpoint
from gdb.dap.server import send_event


class Elsewhere(Exception):
    """A name is only known at another place of the line."""


class Breakpoint(gdb.Breakpoint):
    """A breakpoint in a line, or one that writes `logMessage` there and lets the
    program go on."""

    def __init__(self, logMessage=None, **place):
        super().__init__(**place)
        # Every second part is an expression, as in `println!`.
        self._message = logMessage and re.split(r"{([^{}]+?)(?::#?\?)?}", logMessage)
        self._condition = None
        self._skip = 0
        self._passed = 0
        # The places of the line where each function that runs has been.
        self._seen = {}
        self.told = None
        if self._is_in_line():
            self._comes_to_line()

    @property
    def condition(self):
        return self._condition

    @condition.setter
    def condition(self, text):
        # GDB refuses a text that means nothing there. When it finds that out
        # later, it leaves the breakpoint out without a word.
        own = gdb.Breakpoint.condition
        own.__set__(self, text)
        own.__set__(self, None)
        if text != self._condition:
            self._condition, self._passed = text, 0

    @property
    def ignore_count(self):
        return self._skip

    @ignore_count.setter
    def ignore_count(self, count):
        if count != self._skip:
            self._skip, self._passed = count, 0

    def stop(self):
        """Whether the program stops, which GDB asks at each place."""
        if not self._comes_to_line():
            return False
        try:
            if self._condition and not self._evaluate(self._condition):
                return False
            if self._passed < self._skip:
                self._passed += 1
                return False
            if self._message is None:
                return True
            self._write()
            return False
        except Elsewhere:
            del self._seen[self._function()]
            return False
        except gdb.error as error:
            self._refuse(error)
            return True

    def _write(self):
        parts = list(self._message)
        for at in range(1, len(parts), 2):
            try:
                value = self._evaluate(parts[at])
                printer = gdb.default_visualizer(value)
                parts[at] = str(value if printer is None else printer.to_string())
            except gdb.error as error:
                parts[at] = f"<{error}>"
        # The IDE shortens the values.
        send_event("output", {"category": "console", "output": "".join(parts), "data": parts})

    def _refuse(self, error):
        text = f"The condition {self._condition} cannot be checked: {error}\n"
        send_event("output", {"category": "important", "output": text})
        place = breakpoint._breakpoint_descriptor(self)
        place.update(verified=False, message=str(error))
        send_event("breakpoint", {"reason": "changed", "breakpoint": place})

    def _evaluate(self, expression):
        try:
            return gdb.parse_and_eval(expression)
        except gdb.error as error:
            name = re.search(r"No symbol ['\"](\w+)", str(error))
            blocks = [gdb.block_for_pc(place.address) for place in self.locations]
            if name and any(gdb.lookup_symbol(name[1], block)[0] for block in blocks if block):
                raise Elsewhere from None
            raise

    def _is_in_line(self):
        """Whether the program stands in the line already."""
        thread = gdb.selected_thread()
        if thread is None or not thread.is_stopped():
            return False
        here = gdb.newest_frame().find_sal()
        return here.symtab is not None and any(
            place.source is not None
            and (place.fullname, place.source[1]) == (here.symtab.fullname(), here.line)
            for place in self.locations
        )

    def _comes_to_line(self):
        """Whether the program was at no other place of the line before. When it
        is at the same place again, a loop has brought it back."""
        if len(self.locations) == 1:
            return True
        if len(self._seen) > 1000:
            self._seen.clear()
        seen = self._seen.setdefault(self._function(), set())
        place = gdb.newest_frame().pc()
        comes = not seen or place in seen
        if comes:
            seen.clear()
        seen.add(place)
        return comes

    def _function(self):
        """Names the call of a function in which the program is."""
        return gdb.selected_thread().global_num, str(gdb.newest_frame())


def on_change(changed):
    """Tells the IDE about a changed breakpoint. GDB reports each pass, too."""
    if isinstance(changed, Breakpoint):
        before, changed.told = changed.told, breakpoint._breakpoint_descriptor(changed)
        if changed.told == before:
            return
    report(changed)


report = breakpoint._bp_modified
gdb.events.breakpoint_modified.disconnect(report)
gdb.events.breakpoint_modified.connect(on_change)
breakpoint._set_one_breakpoint = Breakpoint
