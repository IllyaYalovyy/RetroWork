# How GDB shows Rust values: in one line, and below it what the source has there,
# such as the fields of the variant that an enum has now or of what a reference
# points to. An expression can also name an item of a collection.
#
# A program can have collections with millions of items, so each one is read when
# it is asked for. A variable can hold anything until it is set, so one that
# cannot be read must not hide the others.

import itertools
import re

import gdb
import gdb.printing
from gdb.FrameDecorator import SymValueWrapper

# How many items of a collection can be listed.
MOST_ITEMS = 1_000_000

gdb.execute("set max-value-size 16777216")

# Finds the printers that come with Rust.
printer_of = gdb.default_visualizer
evaluate = gdb.parse_and_eval
read_variable = SymValueWrapper.value


class Line(gdb.ValuePrinter):
    """A value without parts, or why it cannot be read."""

    def __init__(self, value):
        self._value = value

    def to_string(self):
        try:
            return self._text()
        except Exception as error:
            return f"<{error}>"

    def _text(self):
        value = self._value
        # GDB keeps what it has read, and the user can change a part of it.
        if value.address is not None:
            value = value.address.dereference()
        return value.format_string(max_elements=8, max_characters=60, max_depth=3)


class Text(Line):
    """A string as `printer` writes it."""

    def __init__(self, value, printer):
        super().__init__(value)
        self._printer = printer

    def _text(self):
        return str(self._printer.to_string())


class Unreadable(gdb.ValuePrinter):
    """A variable that GDB could not read."""

    def to_string(self):
        return "<cannot be read>"


class Target(gdb.ValuePrinter):
    """What a reference points to, in the line of another value."""

    def __init__(self, target):
        self._target = target

    def to_string(self):
        return self._target


class Fields(Line):
    """A value with the fields of `inner`, which is the value or a part of it."""

    def __init__(self, value, inner):
        super().__init__(value)
        self._inner = inner

    def children(self):
        for field in fields_of(self._inner.type):
            yield field.name.removeprefix("__"), self._inner[field]


class Items(Line):
    """A collection with the items that `printer` finds one after another."""

    def __init__(self, value, printer):
        super().__init__(value)
        self._printer = printer
        self._found = []
        self._others = iter(printer.children())
        # A map has a key and a value in turn.
        self.is_map = getattr(printer, "display_hint", str)() == "map"

    def count(self):
        if hasattr(self._printer, "num_children"):
            return self._printer.num_children()
        size = re.search(r"\(size=(\d+)\)", self._printer.to_string())
        if size is None:
            self._find(1000)
            return len(self._found)
        return int(size[1]) * (2 if self.is_map else 1)

    def num_children(self):
        try:
            return min(self.count(), MOST_ITEMS)
        except Exception:
            return 0

    def child(self, number):
        self._find(number + 1)
        return self._found[number]

    def children(self):
        return map(self.child, range(self.num_children()))

    def _find(self, count):
        missing = max(count - len(self._found), 0)
        self._found.extend(itertools.islice(self._others, missing))


class Row(Items):
    """A collection of `count` items that are side by side in memory."""

    is_map = False

    def __init__(self, value, first, count):
        Line.__init__(self, value)
        self._first = first
        self._count = count

    def count(self):
        return self._count

    def child(self, number):
        return f"[{number}]", (self._first + number).dereference()


class HashItems(gdb.ValuePrinter):
    """The entries of a hash map or set. The printer that comes with Rust takes
    seconds for a large one, since it looks at all slots before it shows any."""

    def __init__(self, value, show_values=True):
        self._has_values = show_values
        self._table = (value["base"] if show_values else value["base"]["map"])["table"]

    def to_string(self):
        name = "HashMap" if self._has_values else "HashSet"
        return f"{name}(size={self._size()})"

    def children(self):
        slots = self._table["table"]["ctrl"]["pointer"]
        count = int(self._table["table"]["bucket_mask"]) + 1
        # The entries are before the bytes that say which of them are used.
        entries = slots.cast(self._table.type.template_argument(0).pointer())
        memory = gdb.selected_inferior()
        number = 0
        for start in range(0, count, 1024):
            states = memory.read_memory(int(slots) + start, min(1024, count - start))
            for at, state in enumerate(states.tobytes(), start + 1):
                if state >= 128:
                    continue
                entry = (entries - at).dereference()
                if self._has_values:
                    yield f"key{number}", entry["__0"]
                    yield f"val{number}", entry["__1"]
                else:
                    yield f"[{number}]", entry["__0"]
                number += 1

    def num_children(self):
        return self._size() * (2 if self._has_values else 1)

    def display_hint(self):
        return "map" if self._has_values else "array"

    def _size(self):
        return int(self._table["table"]["items"])


def fields_of(kind):
    fields = kind.strip_typedefs().fields()
    return [field for field in fields if hasattr(field, "bitpos") and field.name]


def target_of(value):
    """What the reference `value` points to, if the program can read it."""
    kind = value.type.strip_typedefs()
    if kind.code != gdb.TYPE_CODE_PTR or kind.target().code == gdb.TYPE_CODE_FUNC:
        return None
    try:
        gdb.selected_inferior().read_memory(int(value), 1)
        return value.referenced_value()
    except gdb.error:
        return None


def show_in_line(value):
    """The printer for a part in the line of another value."""
    target = target_of(value)
    return None if target is None else Target(target)


def show(value):
    """The printer for `value`, or None to leave it to GDB."""
    try:
        target = target_of(value)
        if target is not None:
            return gdb.printing.make_visualizer(target)
        kind = value.type.strip_typedefs()
        if kind.code == gdb.TYPE_CODE_VOID:
            return Unreadable()
        printer = printer_of(value)
        if printer is not None:
            if not hasattr(printer, "children"):
                return Text(value, printer)
            if kind.name.startswith(("alloc::vec::Vec<", "&")):
                for _, first in printer.children():
                    return Row(value, first.address, printer.num_children())
            return Items(value, printer)
        if kind.code == gdb.TYPE_CODE_ARRAY and value.address is not None:
            first = value.address.cast(kind.target().pointer())
            return Row(value, first, kind.range()[1] + 1)
        if kind.code in (gdb.TYPE_CODE_STRUCT, gdb.TYPE_CODE_UNION):
            return show_struct(value)
        return Line(value) if kind.code == gdb.TYPE_CODE_PTR else None
    except Exception:
        return Line(value)


def show_struct(value):
    inner = value
    fields = fields_of(value.type)
    names = [field.name for field in fields]
    if names == ["pointer", "vtable"]:
        try:
            gdb.set_convenience_variable("object", value)
            return gdb.printing.make_visualizer(evaluate("*$object"))
        except gdb.error:
            return Fields(value, value)
    # An enum has one field, which is the variant.
    if len(fields) == 1 and fields[0].type.name == f"{value.type.name}::{names[0]}":
        inner = value[fields[0]]
        fields = fields_of(inner.type)
    return Fields(value, inner) if fields else Line(value)


def variable_or_void(variable):
    """The value of `variable`, or one of a type that Rust does not have. GDB
    cannot read a reference to an enum before it is set."""
    try:
        return read_variable(variable)
    except gdb.error:
        return evaluate("$unreadable")


# A name with an index in which there is no other one.
INDEXED = re.compile(r"((?:[\w$.]|::)+)\[([^\[\]]+)\]")


def evaluate_with_items(text, *args, **options):
    """Evaluates `text`. GDB itself refuses the index in `tokens[2].kind` when
    `tokens` is a vector, and the one in `counts["fox"]`."""
    number = 0
    while found := INDEXED.search(text):
        number += 1
        gdb.set_convenience_variable(f"item{number}", item(found[1], found[2]))
        text = f"{text[:found.start()]}$item{number}{text[found.end():]}"
    return evaluate(text, *args, **options)


def item(collection, index):
    """The item of `collection` at `index`, which are expressions."""
    printer = show(evaluate(collection))
    if not isinstance(printer, Items):
        return evaluate(f"{collection}[{index}]")
    # GDB would call a function of the program to make a string.
    wanted = index if index.startswith('"') else evaluate(index)
    if printer.is_map:
        entries = printer.children()
        # The program waits meanwhile, and this is done at each stop.
        for (_, key), (_, value) in itertools.islice(zip(entries, entries), 10000):
            if key.format_string() == str(wanted):
                return value
    elif 0 <= int(wanted) < printer.count():
        return printer.child(int(wanted))[1]
    raise gdb.error(f"{collection} has no item {wanted}")


gdb.pretty_printers.append(show_in_line)
gdb.default_visualizer = show
gdb.parse_and_eval = evaluate_with_items
SymValueWrapper.value = variable_or_void
try:
    import gdb_lookup

    gdb_lookup.StdHashMapProvider = HashItems
except ImportError:
    pass
