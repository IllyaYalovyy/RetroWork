# Writing plugins

Users can install declarative and process packages by placing each package
directory under the selected package root. A language adapter, project
provider or native UI renderer is a compiled-in Rust module and requires an
application rebuild. The package API version in `requires-api` follows semver
and is checked at activation. Process packages also negotiate wire protocol
version 0 before the first invocation.

| Extension type | Supported contributions |
|---|---|
| Declarative package | Extension data, menu items, toolbar items and shortcuts targeting existing commands |
| Process package | The same manifest contributions, plus commands implemented out of process with output and status effects |
| Compiled-in module | Commands, menus and context menus, toolbar items, shortcuts, views, document factories, services and extension points. Native renderers use workbench APIs. |

## Declarative package

A directory with a `package.toml`, placed in the packages directory
(`--packages` or `$RETROWORK_PACKAGES`). It contains no code.
It can contribute data to extension points of modules it depends on, and
menu items, toolbar items and shortcuts that run those modules' commands.
Unknown keys are errors.

```toml
id = "sample.workspace"            # dotted lowercase id
name = "Sample Workspace"
version = "0.1.0"                  # semver
kind = "declarative"
requires-api = "^0.1"              # platform API version

[[dependency]]
id = "retrowork.logs"
version = "^0.1"                   # what Help > List Modules shows for it

[[extension]]                      # the Log Explorer's source list
point = "logs.sources"
data = { id = "auth", title = "auth.log", group = "services", path = "data/auth.log" }

[[menu-item]]
menu = "filters"
id = "errors-only"
title = "Errors Only"
command = "logs.filter.set"
args = { query = "level:error" }
order = 10                         # optional

[[toolbar-item]]                   # same keys as a menu item, without `menu`
[[key-binding]]                    # key = "ctrl-1", command, args
```

A package is loaded completely or not at all: if any extension is rejected
(for example a log file that does not exist), none of its contributions
appear, and the Output says why. `packages/sample-workspace` is a complete
example.

Key chords use `ctrl`, `alt` and `shift` with a letter, digit, named key or
`f1` to `f12`. A chord without `ctrl` or `alt` is only accepted for function
keys, so a shortcut cannot swallow typing. The first module to bind a chord
keeps it.

## Process package

`kind = "process"` adds an executable and the commands it implements:

```toml
[process]
command = "retrowork-plugin-sample"   # in this directory, or next to the application
timeout-ms = 5000                     # per request, from submission to reply

[[command]]
id = "sample.top-components.run"
title = "Top Components"
requires-document = { kind = "logs.source", reason = "Open a log to show its top components" }
```

Set `requires-document` when a command needs a specific active document kind.
The workbench shows the supplied reason and refuses the command before it sends a request.

The executable is started on first use and speaks **protocol version 0**
(experimental, will change) on stdin and stdout, one JSON object per line:

```text
host   -> {"type":"hello","protocol":0}
plugin -> {"type":"ready","protocol":0,"plugin":"<package id>"}
host   -> {"type":"invoke","request":1,"command":"<command id>","context":{"document":{...}}}
plugin -> {"type":"result","request":1,"effects":[...]}
       or {"type":"error","request":1,"message":"..."}
```

`context.document` describes the active document (`kind`, `resource`,
`title`, `data`); for a log, `data` holds the filter, counts and up to 5,000
of the records currently shown. Effects are `{"type":"output","lines":[...]}`
(at most 500 lines of 4 KiB) and `{"type":"status","text":"..."}`.

Rules the host enforces: a reply must come within the timeout; messages are
at most 1 MiB; anything other than the reply to the current request is a
protocol violation. On a timeout, exit or violation the process is killed and
the user sees the error; the next request starts it again. At most one
request runs and four wait; more are refused. stderr is discarded.

Limits today: plugins run with the user's privileges, cannot add views, and
cannot cancel requests. Processes that a plugin starts end with it, unless they
leave its process group. `plugins/external-sample` is a complete plugin that shares no code with
RetroWork.

## Build and test the examples

Install RetroWork as described in the [README](../README.md#install-on-linux).
From the checkout, copy both examples to a separate directory. The
declarative package needs only its manifest and log files. Build the process
example and place the executable beside its manifest:

```sh
prefix="$HOME/.local"
examples="$HOME/retrowork-examples"
mkdir -p "$examples"
cp -R packages/sample-workspace packages/sample-top-components "$examples/"
cargo build --release --locked -p retrowork-plugin-sample
install -m 755 target/release/retrowork-plugin-sample "$examples/sample-top-components/"
cd "$HOME"
"$prefix/bin/retrowork" --samples --packages "$examples"
```

In the **Sources** tab, open `auth.log` under **services**. This uses the
declarative package's relative resource path. Choose **Filters > Errors Only**
or press **Ctrl+1** and check
that **3 of 12 records** remain. Choose **Tools > Top Components (process
plugin)**. Output lists two records from `auth.db` and one from
`auth.session`, and the status bar reads **Top components: 2 found**.
Run with `--samples` alone to try the copies shipped in the installation.
From the checkout, run the native installation scenario with mouse and
keyboard input:

```sh
cargo build --locked -p retrowork-demo -p retrowork-plugin-sample
cargo run --locked -p retrowork-testkit --bin retrowork-e2e -- --only installed-application
```

For a compiled-in UI example, run `cargo run -- --samples` from the checkout.
Open **Native Sample** in the bottom dock and click **Increment**. Press
**Enter** and **Space** while the button has focus. The count should reach
three. The `native-plugin-view` scenario automates those inputs. The
[Rust workflow](../README.md#rust-mvp-workflow) exercises the compiled-in
Rust language adapter and Cargo provider.

## Modules that use the open projects

A bundled module can depend on `retrowork.projects` and read the open projects
from the `ProjectWorkspace` service: `open_projects()` returns each project's
name, canonical root and declared generated paths, oldest first. It is cheap
enough to call on every render, so a module compares it with what it last used
instead of subscribing. File Finder (`plugins/file-finder`) is the working
example: it keeps one index for all projects, reads only a newly opened project,
and re-checks that a project is still open before it opens one of its files.

## Comment files

Other programs can read the comments on code, reply to them and add some. In
the state directory, `$XDG_STATE_HOME/retrowork-demo` by default, `comments`
has a folder for each repository. Its name is the one of the main worktree
with a digest of its path. Each comment is a JSON file in it:

```json
{
  "schema": 1,
  "path": "src/main.rs",
  "lines": {
    "line": 7,
    "code": ["    let question = remember_the_question();"],
    "before": ["", "fn second() {"],
    "after": ["    repeat(question);", "}"],
    "within": ["fn second() {"]
  },
  "entries": [
    { "author": "user", "written": "2026-01-02T03:04:05Z", "text": "Why this name?" },
    { "author": { "assistant": "Claude" }, "written": "2026-01-02T03:05:00Z", "text": "It is `answered` later." }
  ]
}
```

- `path` is relative to the root of the worktree, with `/` between the parts.
- `line` counts from one. The comment is found by `code` first, so the number
  only has to be about right. `before`, `after` and `within`, the first lines
  of the blocks around the code, can be left out. They help to find short or
  repeated lines and code that was edited.
- `written` tells the remarks of a comment apart, so each has a time of its
  own. `text` is Markdown. Images in it are not loaded. A link to
  `src/main.rs:12` goes to that line of the worktree.
- `resolved` is true for a settled comment. `original` has the code that the
  comment was made on, if it reads differently now. `deleted` is true when
  the user deleted the lines.
- `critical` is true if the lines do great harm as they are: they destroy data,
  open a security hole or make the program crash in ordinary use. Such a comment
  is red, and its file comes first. Use it rarely, or it means nothing.
- `topic` tells what a remark of a review is about, and the card names it:
  `mistake`, `concurrency`, `performance`, `naming`, `structure`, `idiom`,
  `nitpick`, or `requested` for what the user asked for in their own words. It can
  be left out.
- `unasked` is true if the assistant made the comment by itself, and `unread` until the
  user has seen it. `dismissed` has the time at which the user dismissed it. Other
  programs leave these three out.

To reply, read the file, add an entry, write the result to a new file and
rename it over the old one. The file name of a new comment is free, except
that it ends in `.json`. RetroWork shows the change at once.

## Project provider (bundled module)

Support for a build tool is a bundled module that depends on
`retrowork.projects` and registers a `ProjectProvider` with the
`ProjectRegistry` service during activation. In its function `works` it shares the same
provider with `share_provider`, for what runs beside the files. Cargo and Ninja are
working examples. Providers describe discovery invocations, parse captured output,
declare actions, check availability, plan invocations and interpret output.
They must not retain session state or touch the UI, and read files and run queries only
with the `Files` or `Tools` that a function gets; Projects
owns execution, cancellation and presentation. Providers are not yet
installable packages.

Each unit and target has a provider-owned ID, separate from its displayed
name and kind. Discovery rejects missing or duplicate IDs. Target sources
are optional: a Ninja output need not have one main source file. Selection
passes these IDs back to the provider; it never infers tool flags from labels.

Declare shared actions using `build`, `run` and `test`. A custom action ID
must start with the provider ID and a dot. Registration creates a command
`projects.action.<action-id>` and a Run-menu item, using the same availability
and task lifecycle as shared actions. Ninja contributes `ninja.clean` this way.
Providers explicitly declare supported actions; the current project's
provider decides availability.

`plan` receives a `Request`: the action, scope, program or test arguments,
the build configuration in effect and the working directory of a run or test
configuration. `plan_source_test` receives it instead when the tests need features
besides those of the build configuration. Projects adds the configurations' environment to the planned
process. Action commands accept only `{"arguments": [...]}`.

Build configurations belong to the Projects contract; their settings belong
to the provider. A provider that has build settings returns its defaults from
`default_build_configurations`, describes its settings for the dialog with
`build_settings` (text, words, flag, one of, any of), checks them with
`check_build_configuration`, and may read facts to check against with
`configuration_facts`, which gets `Tools` for the files and for short
queries of a tool. Cargo reads its settings into `CargoSettings`. Providers
without build settings, such as Ninja, keep the defaults: no
configurations. Other modules read the build configuration in effect with
`ProjectWorkspace::build_configuration_at` and are told about changes through
`ProjectWorkspace::observe_configurations`; the Rust module uses both to
reconfigure rust-analyzer. `ProjectWorkspace::set_scope` selects a unit or
target as the Projects tree does.

`output_reader` returns what reads the output of one run, line by line. It may remember
earlier lines, and tells in `finish` what is left when the tool has ended. A closure is
enough for a tool whose lines mean something each by itself.

A provider reports test runs with `Interpretation::Test` events: a suite, the
announced count, the start and the result of a test, what a test printed, why and
where it failed, and the summary. A suite event may name the scope that runs only that
suite. The provider alone knows how its tool marks these, so it also tells the output
of a test from a result that this output only looks like. Projects takes each event as
it is, and shows the lines of `TestEvent::Output` beside the test. It flags suites whose
results do not match what they announced or reported. `split_test_name` divides the name
of a test into the part that groups it and its own.

`debug_test` answers how to debug one test of the results: which target to build, and
the arguments with which its program runs only this test. It gets the scope of the
suite, if that has one, and may refuse with a reason, which the disabled command shows.

A provider whose commands have options that only serve the IDE, or a launcher,
returns the command that a person would type from `typed`. Build in Output and
questions show that one.

A language module that runs code of a project to analyse it, such as build scripts or
checks, implements `RunsCode` and registers it with `ProjectWorkspace::register_code`. It
names what it would run and what is off. Projects asks the user, keeps the answer and
shows in the status bar what is off, so the module has no question of its own. It asks
`ProjectWorkspace::may_run_code` before it runs anything, unless the user has chosen
something in its settings. An answer counts as a change of the configurations for
`observe_configurations`. The module can add its settings to the menu `MENU_CODE`, which
opens from the status bar.

With `ProjectWorkspace::register_references` a language module changes the code that
refers to a file when the user renames that in Projects. `References::check` says
before the name is asked for whether this is possible, or why the code stays as it
is. A row of a source tree can be renamed if `TargetSourceTree::names` has its file
or folder.

A language module adds a `Language` for its file extension with `share_language` in
its function `works`. Its `test_place` finds the declaration of a test by its full name, from
the main file of a target, so that Test Results can open a test whose place the harness
does not name.

With `ProjectWorkspace::register_source_tests` a language module tells which tests a file
has, for a file extension. Its `SourceTests::in_file` returns the single tests with their
lines, and `at` the innermost test, test module or program at a position, each as a
`SourceItem` with the project, the target and the arguments. Projects has the commands
Run at Cursor and Test at Cursor, and the marks beside the tests, which it draws again when
`revision` changes. All of these say why nothing can run if the module returns a reason.
A module with a debugger adds its command to the menu of the marks, `TEST_MARK`, and starts
with `ProjectWorkspace::debug_source_test`. The Rust module answers from the runnables of
rust-analyzer.

A provider whose harness can list its tests gives the command for that from
`plan_test_module`, and `listed_test` reads the names from its output.
`is_test_in_module` tells which of them a module has, since only the provider knows how
its names are built. `plan_exact_test_batches` then plans the runs of these tests. A
coverage run has to do with one of them.

Test configurations need nothing more from a provider: they hold a scope, a module or
test names, and arguments, and Projects hands them to the methods above.

For Rerun Tests and Rerun Failed Tests, Projects picks the scope: the suite's
own scope when every chosen test belongs to one suite that has one, else the
run's scope. The run's scope is used only after a run that exited
successfully, which shows every suite ran, and a chosen name must not also
belong to a test that was not chosen; otherwise the rerun is refused with
that reason and nothing starts. `select_tests` then turns the run's options into options for
only the chosen names on that scope, or says why it cannot; the default
refuses, and Projects then reruns only whole runs. A test run whose tool
cannot start leaves the previous results, output and problems in place.

## Language server adapter (bundled module)

Support for a language server is a bundled module that depends on
`retrowork.language-server` and registers a `ServerSpec` with the
`LanguageServers` service during activation; `plugins/rust` registers
rust-analyzer this way. The spec holds everything specific to the server:
which languages it handles, by the names they are registered with as described in the
next section, how to run it, its initialization options, how
long it may take to start, what to tell users who have not installed it, and
`root`, which picks the folder it analyses for a file. `root` runs on the UI
thread when a document first opens and may look at metadata but not read
files. Names must be unique; a second registration of a name fails
activation.

`language_title` is the language in the words of the user, which status texts name.
Optional fields say what only this server does, and are `None` (or `Value::Null`) for a
server that keeps to the protocol:

- `experimental_capabilities`: the extensions that the server is told the client knows.
- `status`: the notification with which the server tells the health of its analysis and
  whether it is at rest. Without it the status bar follows the progress it reports. A
  `reload_request` needs it, because it is sent at rest.
- `formatting_hint`: why formatting failed or was answered with `null`, and what the user
  can do. Without it `null` means that nothing is to change.
- `go_to_command`: the command in the hover's `actions` that leads to a type.
- `documented_item`: the item that a web address in the documentation describes, with the
  `workspace/symbol` parameters that find it. The link then opens the source.

The Language Servers module starts, synchronizes, stops and restarts the
server, shows its diagnostics in the editor and Problems, and runs Go to
Definition, Find References, Document Symbols, completion, signature help,
documentation, rename and code actions for it, each only when the user runs
its command; the adapter writes no code for these. Other modules call `LanguageServers::request` with a document
and a method, and receive the answer on the UI thread. An answer for text that
changed meanwhile arrives as `RequestError::Outdated`; a cancelled request
never answers.

A tool that finds problems in an open document puts them on the document's
editing session with `DocumentSession::set_diagnostics`. The editor underlines
them and Problems lists them; `DocumentSession::cursor` is where the editor's
cursor is.

## Source editor language (bundled module)

1. Implement `retrowork_platform::Module` and declare a dependency on
   `retrowork_editor::MODULE_ID` in its manifest.
2. In `activate`, get `retrowork_editor::SourceLanguages` with
   `cx.require_service()` and call `languages.register(cx, rules)?` with
   a `SourceLanguage`. Give it a unique lowercase name and what recognizes its
   files: exact extensions without dots, exact file names, or the programs
   named in a first line that starts with `#!`. Without a grammar of that name, `grammar`
   names the language whose colors it borrows. `line_comment` is the comment that
   Toggle Comment inserts and removes, with the signs of its `documentation`, which
   Enter and folding keep apart. `block_comment` is one with an end, which Toggle
   Comment uses where there is no other. Without both the command is unavailable.
   `indentation` is the convention of the language, if it has one. Each `ClosingPair` specifies an opener and closer. Use
   `code_only` to suppress pairing in strings and comments when a grammar
   supplies syntax context. An empty list disables automatic pairing for
   the language. Turn `match_brackets` on once the comments and `quoted` describe
   what is not code: each `Quoted` has the signs around a string, and says whether
   a backslash escapes in it. Set `after_space` of the line comment and
   `escapes_code` for languages like that of a shell.
3. Add the module to the application builder. The demo adds
   `apps/demo/src/language_sample.rs` with `--samples`. Open an `example.rws`
   file, type `<` at the end of a line to get `<>`, and use Edit →
   Toggle Comment or Ctrl+Shift+C to add or remove `#` on selected lines.

The Editor resolves the rules from the current file path and the first line, including
after Save As or reopening a saved tab. An unclaimed file uses plain text. Language
servers find the language of a file in the same way when it is opened or gets another
name, so a server can serve a file that has only a known name or first line. It is told
the name of the language as its language id.

If a tool of your language writes files in a language that another module registers, add
their names to that one with `register_file_names` instead of registering it again.
The Rust module does so for `Cargo.lock`, which is TOML. The Editor itself only names
files that no plugin here can take over.

If a formatter of the language has settings for the indentation, call
`retrowork_editor::share_formatter_settings` in the function `works` of the crate with
the names of the file and a function that reads its text. `plugins/rust/src/formatter.rs`
does so for `rustfmt.toml`. The Editor looks for the file, and reads it again when it is
saved.
Duplicate names, extensions, file names or programs fail registration. Registrations commit with their
module and are removed at platform shutdown. `SourceLanguages::get`,
`for_path`, `for_file` and `contributor` expose the committed rules and their
owner.

Use a canonical grammar name such as `rust` to select highlighting already
compiled into the application. Its grammars are features of `gpui` in
`apps/demo/Cargo.toml`. The `text` name is reserved for plain text.
Editor component aliases such as `rs` are rejected because they share the
canonical language's editing configuration. A unique name without a compiled
grammar still supports recognition, comments and pairing. Workbench uses the
generic component settings for structural brackets and Enter indentation on
registered languages. For language-server features, also register a
`ServerSpec` as described above. The server
executable can be installed independently. Adding or changing a language
registration, adding an adapter or compiling a new highlighting grammar
requires a custom application build. The demo's `--samples` flag activates
the bundled example in an existing build.

## Bundled module

A Rust crate implementing `retrowork_platform::Module`, compiled into the
application by adding it to the builder (`apps/demo/src/lib.rs`). It can use
everything in `ActivationContext`: commands, menus, context menu items,
toolbar items, shortcuts, status labels, docked views, document factories, services and
extension points.
It describes content with the platform's view models and never depends on
GPUI. `plugins/log-stats` is an example built only on public APIs of the
platform and the Log Explorer.

Bundled modules are part of the application build. They are not installable
by users.

### What a tool prints

A module whose tool prints text adds a source to the Output pane, not a pane of its
own. The source is a view at `ViewLocation::Output`:

```rust
let (id, order) = (ViewId::literal("example.output"), 70);
cx.view(id, "Example", ViewLocation::Output, order, Rc::new(Printed(log)))?;
```

`Shell::show_view` with the id of the source chooses it and brings the pane to the
front. When an action fails that the user started, call `Shell::show_failure` instead,
but not for work in the background. It does the same, except that a pane in which the
user may be typing, such as a terminal or a field, stays in front. From a list or from
read-only text, the keyboard goes to the pane that is shown. If another view tells
more about the failure, call it for that view too, after the source. Give the id to
`Shell::set_failure` too, so that a click on the message shows the source. The lines
are a `TextModel`: selection, search, colours and links to files work without more
code. `reveal` takes the user to a line. For each line in `unseen`, the view gets
`ViewEvent::LineSeen` once that line is on the screen.

## Native view adapters

For toolkit-independent content, use the built-in view models. For native
GPUI elements, define a `NativeModel` with an associated event type and a
`NativeProvider` that returns the model and handles those events. A
`ViewRenderer` names the same model type. Register it through `ViewRenderers`
from a module that depends on `retrowork.workbench`. Native model/event data
stays in Rust; type erasure occurs only at the registry boundary. Wrong
event types are rejected and renderer lookup checks the concrete type.

`ViewContext` exposes GPUI's window/app and view-scoped helpers, without the
concrete workbench entity. Use `listener` to map pointer or keyboard input to
a typed event; its destination is bound to the owning provider. Other functions for GPUI
need the [guard](#panics) of the module. Write sizes with
`retrowork_workbench::px`, so that they follow the zoom of the window. Use
`focus_handle` for persistent control focus. Declare observable IDs with
`ViewRenderer::controls` and attach `Control` through `observe`, including
value, focus, selection and disabled reason where relevant. Tests reject
missing declared IDs and duplicate observed IDs. Native plugins remain
trusted code: these contracts cannot detect an interactive element a plugin
never declares.

`apps/demo/src/custom_view.rs` demonstrates a counter driven by pointer,
Enter and Space, with headless input tests. GPUI's focused
`on_click` controls already handle Enter/Space releases; do not add a second
increment in a key-down listener.

## Files and programs

A module never reads a file or starts a program on the thread of the window. It writes a
`Work` or a `Question` (`retrowork_host::work`), a small serializable value whose `run`
or `answer` gets the `Place` with the files, and names it in the function `works` of its
crate, which `Module::works` calls. The helper calls it too, and is built without the
feature `window` of the crate: a work must not use anything from `src/window`. In the
window the module asks with `cx.services.host()`, or `own_host()` for files that belong to the
user and not to the project:

```rust
#[derive(Debug, Serialize, Deserialize)]
struct CountLines(PathBuf);

impl Question for CountLines {
    const NAME: &'static str = "count the lines of a file";
    type Answer = Result<usize, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let text = place.files().read_to_string(&self.0);
        text.map(|text| text.lines().count()).map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

let counting = cx.services.host().ask(CountLines(path), |count, cx| {
    if let Ok(count) = count {
        cx.shell.set_status(format!("{count} lines"));
    }
});
```

Keep the returned `Running` as long as the answer is wanted; dropping it ends the work.
`detach` lets it run to its end. Ask one question for all that an answer needs: each one
can take a trip over a network. The names of works are plain words and unique in the
application.

A `Work` can tell something before it ends, and take requests. `Host::start` returns at
once, too, and calls back for each event and for the answer. `retrowork_host::run` runs
a tool in a work and tells its lines. A work that can take long looks at `link.is_over()`
or hands `link.over()` on, because nobody waits for its answer after that. A callback
runs with the services of the module that asked, so a module whose functions other
modules call keeps its own host from `ActivationContext::host`.

What the works of other modules need, such as a function for the files of a language, is
shared with `Works::share` and found with `Place::shared`.

`WatchFiles` tells which files change. To change several files at once,
make a `WorkspaceEdit`. Tests give a platform files in memory with
`PlatformBuilder::files` and wait for all answers with `Platform::settle`.

## Services, resources and commands

Services retain their module owner. Activation-time lookup rejects access
outside the module, core and declared dependencies. Command handlers,
availability checks, document/view events and worker completions receive
`ServiceAccess`, preserving that same scope after activation. Direct host
access through `Platform::services` remains unrestricted.

Use `Registry<T>` for dependent contributions. Registration is staged,
retains the contributor and is removed on shutdown. Register cancellable
workers or other disposable resources with `ActivationContext::manage`.
`ModuleResource::shutdown` must be short and nonblocking. Resources are
stopped in reverse activation order; failed activation disposes its staged
resources. Resources of a module that [panicked](#panics) stop with the application.
This is not hot unload.

Workers use an inbox producer. `try_post` returns rejected work immediately
when full or closed. `post_blocking` waits for capacity on workers and always
rejects calls from the creating UI thread. Both return ownership of rejected
completions. Close wakes blocked producers; treat closure as cancellation.
Only the host drains the queue and installs its waker.

Register a `CommandDefinition` through `ActivationContext::register_command`, adding its predicate with `available_when`. Identity, title, handler and availability commit together. The `command` convenience method remains available for commands without a predicate. Checks must be cheap and pure. The workbench shows the reason on unavailable controls, and command dispatch enforces it for shortcuts and queued calls too. Availability checks do not replace validation of arguments inside a handler. A context menu is about one place, so leave out what will never work there with `in_context_when_available`, or with `in_context_when` if only some refusals mean that. `command_keywords` adds words that people may look for the command by; the command palette finds it by them as well.

An error that a command or a view event returns is told by the platform: in red in the
status bar and as an error in the Output, after the title of the command or the view.
So write only the reason. For work that fails later, call `Shell::report_failure` with
the whole message, or `Shell::set_failure` with the view that shows the details.

### Panics

The platform catches a panic in all code of a module that it calls: the manifest,
`Module::works`, the activation, commands and what they answer about themselves, views,
documents, observers, session states, status labels, settings, answers of works and native
renderers. A module that panics before it is active is listed as rejected. Any other is off
from then on, as its state can be half changed. Its views and documents show the message
with a button to restart, its commands are refused with it, and Output and the status bar
tell of it. What the module asked the shell for in that call is not done.

Code that the platform does not call itself needs a guard, so that a panic counts for the
module that wrote the code:

- **Functions for GPUI.** GPUI calls what a renderer hands to it, such as a function that
  paints or takes a click, after `render` has returned. `ViewContext::listener`,
  `component_listener` and `EventSink::send_from` are guarded. In every other such function
  call your code through `ViewContext::guard`. The guard has to be inside of the function: a
  panic that goes through GPUI leaves its window unusable.
- **Contributions.** A `Registry` hands out each value as `Contributed`. Call its code with
  `call` or `call_with`, and go on without it if that is an error. `into_data` is for values
  without code.
- **Replies.** Keep `Caller::now()` with a callback that another module passes to you, and
  call it through that. With `call_with` the callback finds the services of its own module.

Three more things to know:

- A failed module still gets the answers of its works, its time limits and the end of each
  save, because other modules can wait for what it does then. If a contribution panics
  before it keeps your callback, `call_with` gives the error and no reply comes.
- A document is still asked for its session, so unsaved text stays in the recovery files
  and comes back after the restart. The session state that is saved is the one from before
  the panic. If `SessionState::restore` itself panics, the next start begins without it.
- A service is called directly, so a panic in it counts for the module that called it. A
  panic in the workbench, GPUI or the component library itself still ends the application.

With `--samples`, **Tools > Panic in a Command** and **Tools > Panic in a View** show this
with `apps/demo/src/panic_sample.rs`. **Window > Panel** opens its view. Restart between
them, because the first one turns the module off.

## Settings

Register a setting with `ActivationContext::setting` and a `SettingDefinition`: a
`section.name` key in lowercase letters, digits and hyphens, a typed default and a
description. The type is anything `serde` can read from and write to TOML. `one_of`
lists the values to choose from with their names. `offers` makes such a list anew
whenever the setting is shown, and other values are allowed as well. `check` refuses
values that have the right type but are not acceptable, with the reason;
`restart_required` marks a setting that is read only at start-up, which also keeps it
out of project files because start-up comes before any project opens; `user_only` keeps
it out of project files. The returned `Setting<T>` reads the value in effect with `get`,
so read it where the value is used and a saved change applies without a restart. A
setting has its default while modules activate; the user file is read once every module
is active, and the file of a project a moment after that project opens. Registration is
staged like other contributions and is removed when the module stops. Do not register
secrets or machine-local state as settings; keep them in the application's state folder.

People write `name = value` inside the `[section]` table of the user file or
of the active project's `.retrowork/settings.toml`. The project file overrides
the user file, which overrides the default. A file with any unknown key, wrong
type, refused value or syntax error is not applied at all; its last valid
values stay in effect and the Output names the file, key and reason. File >
Settings… shows the setting in the section of its key, with a control that
follows from its type, so there is nothing else to register. Its name there is
the second part of the key: `format-on-save` becomes "Format on Save".
Settings stand there in the order in which they were registered, so begin with
the one that people look for most. Write the description for people who read
it on that page.

## Logical projects and source documents

Projects owns `.retrowork/project.toml`, Open Folder and Close Project, and multiple independent
sessions. A provider's `logical_roots(&Project)` suggests categorized relative
paths. Explicit configuration mappings replace suggestions. The shared categories
are Sources, Tests, Resources, Libraries, Documentation, Project Files and Other;
build units and actionable targets remain under Build Targets. Projects enumerates
folders lazily and scopes every tree item and asynchronous result to its project.

`Shell::choose_folder(FolderRequest)` requests the system folder picker; its
confirmation invokes the supplied command with a `directory` argument. Cancelling
invokes no command. The platform request contains no GPUI objects.
`Shell::confirm_then(document, Question, event)` asks a yes-or-no question
before something is lost and delivers the event to the document only if the user
presses the button named by `Question::agree`. It refuses a second question
while one awaits its answer. Time passes before the answer, so the receiver
checks again what it asked about.
`CommandContext::close_documents` closes several documents after one question about all
that have unsaved edits, and gives the tabs to a callback; `Shell::reopen_tabs` opens
these again. A document that is about a file or folder without being that file says so
with `ViewProvider::subject`, so that it closes with its project.
`ViewContent::Source(SourceModel)` carries shared text, the last `Reveal`
request (a one-based line and character column with a serial), and a
loading/error message. The workbench owns the editor component, cursor,
selection and scrolling, keyed by stable document ID and released on close.

A `DocumentFactory` returns a document at once, which then asks for its contents.
`ViewProvider::loaded` says when they are there. A document that shows a file calls
`Shell::file_found` with the path that it found, so that a file has one tab however its
path is written.

To open a file from a bundled module, depend on `retrowork.editor` and call
`retrowork_editor::open_source(shell, path, point)`. It opens the file in a
source tab, or switches to the tab already showing it, and moves the cursor to
the `TextPoint`. It also adds the place left to the navigation history that
Back and Forward walk, so a module records nothing itself. When the place is
known only after the file has loaded, call `open_source_file` first and
`reveal_source` then. `retrowork_editor::move_source` gives a file or folder another
path. The Editor module owns that document kind and File → Save, Save As…,
Save All and Reload from Disk. It needs no other module, so an application
that edits files does not have to bundle Projects.

A module that keeps something by path has to follow files that get other paths. Its
`DocumentObserver` receives the old and the new path of each file or folder in
`files_moved`, also of files that are not open and when an undo moves them back.
`document_file::moved_path` says where a path in a moved folder leads afterwards.
Whoever moves files in another way calls `Shell::files_moved` when they are in their
new places.

## Forms and lists of found lines

A view whose user changes values returns `ViewContent::TreeForm(tree, form)`, or a
tree with a `bar` when the values decide what the tree lists. Describe each value
as a `FormField` with a `FieldValue`; the workbench has the controls and sends
`ViewEvent::FieldChanged(id, input)`. Return an error to refuse a value: its
reason is shown at the field and what was typed stays there. `Shell::request_field`
puts the keyboard into a field, and `Shell::request_focus(FocusTarget::ViewTree(view))`
into a list. A command that shows a list can ask for that before the rows were read.

A module that finds lines in files, as a search does, gets a list for them from the
service `retrowork_editor::found::FoundLists`. Fill it with `FoundList::show`,
return its `rows()` in the tree of the view, and hand the view's events to
`handle`. The lines then follow the edits of open documents, are looked at in a
preview tab, and Next Result and Previous Result walk through them.
