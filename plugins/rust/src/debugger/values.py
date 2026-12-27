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
from gdb.dap import scopes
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
        return self._value.format_string(max_elements=8, max_characters=60, max_depth=3)


class Text(Line):
    """A string as `printer` writes it."""

    def __init__(self, value, printer):
        super().__init__(value)
        self._printer = printer

    def length(self):
        """Its bytes, if the printer counts them."""
        return getattr(self._printer, "_length", None)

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

    def length(self):
        return self.count() // (2 if self.is_map else 1)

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
    fields = fields_of(value.type)
    if [field.name for field in fields] == ["pointer", "vtable"]:
        try:
            gdb.set_convenience_variable("object", value)
            return gdb.printing.make_visualizer(evaluate("*$object"))
        except gdb.error:
            return Fields(value, value)
    variant = variant_of(value.type.strip_typedefs())
    inner = value if variant is None else value[variant]
    return Fields(value, inner) if fields_of(inner.type) else Line(value)


def variant_of(kind):
    """The only field of an enum, which is the variant that a value has."""
    fields = fields_of(kind)
    if len(fields) == 1 and fields[0].type.name == f"{kind.name}::{fields[0].name}":
        return fields[0]
    return None


def variable_or_void(variable):
    """The value of `variable`, or one of a type that Rust does not have. GDB
    cannot read a reference to an enum before it is set."""
    try:
        return read_variable(variable)
    except gdb.error:
        return evaluate("$unreadable")


# What a program does with a name and GDB refuses. A name has the fields and the
# path before it, as in `self.tokens`. Each pattern finds literals as well, so that
# it does not look for names in them.
TEXT = r'"(?:[^"\\]|\\.)*"'
LITERAL = rf"{TEXT}|'(?:[^'\\]|\\.)'"
NAME = r"((?:[\w$.]|::)+)"
NUMBERED = re.compile(LITERAL + r"|((?:[\w$.]|::)*[A-Za-z_$][\w$]*)\.(\d+)")
INDEXED = re.compile(rf"{LITERAL}|{NAME}\[([^\[\]]+)\]")
METHOD = r"len|is_empty|is_some|is_none|is_ok|is_err"
ASKED = re.compile(rf"{LITERAL}|{NAME}\.({METHOD})\(\)")
VARIANT = r"(?:\w+::)*[A-Z]\w*\b(?![(<{:])"
COMPARED = re.compile(rf"{LITERAL}|\**{NAME}\s*([=!]=)\s*&?({TEXT}|{VARIANT})")
# The variants that the methods ask for.
VARIANTS = {"is_some": "Some", "is_none": "None", "is_ok": "Ok", "is_err": "Err"}
# A name that `name_place` gives.
PLACE = re.compile(r"\$place\d+")


def evaluate_as_rust(text, *args, **options):
    """Evaluates `text` as Rust does. The parts that GDB refuses are replaced by
    their values, so that it understands the rest."""
    places = 0
    while found := first(NUMBERED, text) or first(INDEXED, text):
        places += 1
        part = field if found.re is NUMBERED else item
        name = name_place(part(found[1], found[2]), places)
        text = f"{text[:found.start()]}{name}{text[found.end():]}"
    for pattern, says in (ASKED, answer), (COMPARED, compare):
        text = pattern.sub(lambda found: says(found) if found[1] else found[0], text)
    return read(text, *args, **options)


def first(pattern, text):
    return next((found for found in pattern.finditer(text) if found[1]), None)


def name_place(value, number):
    """A name by which an expression can read `value` and assign to it."""
    if value.address is None:
        gdb.set_convenience_variable(f"value{number}", value)
        return f"$value{number}"
    gdb.set_convenience_variable(f"place{number}", value.address)
    return f"$place{number}"


def read(text, *args, **options):
    """Evaluates `text`, in which a name of a place stands for what is there."""
    return evaluate(PLACE.sub(r"(*\g<0>)", text), *args, **options)


def field(owner, number):
    """The field `number` of the expression `owner`, also through references."""
    printer = show(read(owner))
    for name, value in printer.children() if isinstance(printer, Fields) else ():
        if name == number:
            return value
    raise gdb.error(f"{owner} has no field {number}")


def item(collection, index):
    """The item of `collection` at `index`, which are expressions."""
    printer = show(read(collection))
    if not isinstance(printer, Items):
        return read(f"{collection}[{index}]")
    # GDB would call a function of the program to make a string.
    wanted = index if index.startswith('"') else read(index)
    if printer.is_map:
        entries = printer.children()
        # The program waits meanwhile, and this is done at each stop.
        for (_, key), (_, value) in itertools.islice(zip(entries, entries), 10000):
            if key.format_string() == str(wanted):
                return value
    elif 0 <= int(wanted) < printer.count():
        return printer.child(int(wanted))[1]
    raise gdb.error(f"{collection} has no item {wanted}")


def answer(found):
    """What a method of the standard library says. The program itself seldom has
    a function for it that GDB could call."""
    value, method = read(found[1]), found[2]
    if method in VARIANTS:
        says = is_variant(value, VARIANTS[method])
    else:
        printer = show(value)
        says = printer.length() if isinstance(printer, (Items, Text)) else None
        if method == "is_empty" and says is not None:
            says = says == 0
    return found[0] if says is None else str(says).lower()


def compare(found):
    """Compares with a string or with a variant that has no fields."""
    value, sign, other = read(found[1]), found[2], found[3]
    if other.startswith('"'):
        printer = show(value)
        same = printer is not None and str(printer.to_string()) == other
    else:
        same = is_variant(value, last_name(other))
    return found[0] if same is None else str(same == (sign == "==")).lower()


def is_variant(value, name):
    """Whether an enum has the variant `name` now. None when it can have no such
    variant or is something else."""
    while (target := target_of(value)) is not None:
        value = target
    kind = value.type.strip_typedefs()
    if kind.code == gdb.TYPE_CODE_ENUM:
        has, variants = last_name(str(value)), kind.fields()
    elif variant := variant_of(kind):
        # The type of the value has only the variant that it has now.
        has, variants = variant.name, fields_of(gdb.lookup_type(kind.name))
    else:
        return None
    return has == name if name in [last_name(it.name) for it in variants] else None


def last_name(path):
    return path.rpartition("::")[2]


def read_again(change):
    """Lets GDB read the variables of the calls anew, of which it keeps what it
    has shown, after the user has changed one of them."""
    scopes.frame_to_scope.clear()


gdb.events.memory_changed.connect(read_again)
gdb.events.register_changed.connect(read_again)
gdb.pretty_printers.append(show_in_line)
gdb.default_visualizer = show
gdb.parse_and_eval = evaluate_as_rust
SymValueWrapper.value = variable_or_void
try:
    import gdb_lookup

    gdb_lookup.StdHashMapProvider = HashItems
except ImportError:
    pass
