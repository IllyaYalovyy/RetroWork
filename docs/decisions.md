# Decisions

## Cargo test coverage

Use the installed cargo-llvm-cov 0.9 and the selected Rust toolchain's
LLVM tools. The subcommand runs the instrumented tests, merges profiles
and exports LLVM JSON. Cargo test's existing JSON describes compilation
and artifacts. The coverage export also includes the source counters
needed to distinguish covered, uncovered and unmeasured lines.
Reuse serde_json for the export and tempfile for private report ownership.
The plugin projects the tool's source counters onto lines and does not
instrument code, merge profiles, or parse LCOV.

Reuse the Projects task runner, editor gutter and XTEST harness. The
ordinary gutter marks track edits and have a small shared limit. Coverage
uses a revision-bound snapshot to display a whole measured source and makes
a new one after each text change. The report keeps the text of each measured
file, and the line differences that the review already computes tell which
measured lines are still there. Projects uses Chrono, already in the locked
dependency graph, to format the report completion time in UTC. The standard
library supplies the clock value and Chrono supplies the calendar
formatting.

Test Changes finds the packages to test in the dependencies that
`cargo metadata` reports and that Projects already keeps. The `determinator`
crate answers the same question, but it needs `guppy` with a package graph of
its own, and a second graph of the older commit. A walk over the known
dependencies is enough to leave out the packages that cannot run a change.

## Speed of the full check

Every task waits for `scripts/check.sh`, so what it builds and runs again counts.

- **Only the crates that show the version of the application have it.** These are
  `retrowork-demo` and `retrowork-testkit`. The others keep 0.0.0. Every change raises
  the version, and Cargo builds a crate and all that use it again when its version
  changes, so one version for all built the whole workspace again for each change.
- **The build with coverage is kept.** cargo-llvm-cov deletes it before each run, because
  its report reads every program it finds, also those of older sources. The script
  deletes just these: Cargo names the current ones.
- **`cargo-nextest` 0.9 runs the tests under coverage.** Cargo runs one test program after
  the other, so most of the processors wait for the longest test of each. cargo-nextest
  runs the tests of all programs side by side and cargo-llvm-cov supports it. Several
  `cargo test` at a time would each need their own choice of packages, and with it
  another build. It is a development tool only; its license is MIT or Apache-2.0.
- **The toolkit is optimized a little in development builds.** The headless UI tests spend
  their time in its elements and layout. With `opt-level = 1` for it and its collections
  they take 126 s instead of 287 s, and an empty build folder is filled in 9 minutes. With
  that for all dependencies they take 104 s, but the build takes 23 minutes, for each
  of the configurations that the check builds.
- **Dependencies have no debug information in development builds**, as in the release
  build. Each program held up to a gigabyte of it, which every link copied. After a
  change to Projects the test programs of the application are built in 43 s instead of 120 s.
  Our own crates keep theirs, and backtraces still name the functions of the dependencies.
  A debugger cannot show variables in a dependency; who needs that takes the setting
  for that dependency out for a while.

- **The quick check chooses by package, with names that the UI tests carry.** Cargo knows
  which packages depend on a changed one, but the UI tests all link the whole application,
  so each names the packages it uses. The driver of the UI tests checks the names while a
  test runs: the ids of elements and commands begin with a name of their plugin, and a test
  that uses one of a package it does not name fails. A list that only people keep had left
  out tests that use a single pane of a plugin. Packages that a test uses without such an id
  come from a run with coverage. `determinator` and the `rdeps` filter of cargo-nextest know only about
  dependencies, so they would run all UI tests for each change.
- **cargo-nextest runs the headless UI tests as well.** Its filters choose tests by module
  and exact name, and can say "all others", so that no test runs twice.
- **The quick check always builds the test kit together with the packages it tests.** For
  another choice of packages Cargo turns on other features of the dependencies and builds
  many of them again, which takes about 100 s.
- **The quick check runs its steps one after the other.** More tests at a time do not make
  it faster: the tests of the Rust plugin took 93 s with 14 at a time and 100 s with 8, and
  two of them then failed on their time limits.
- **The quick check runs its tests without coverage.** That way it shares the build of the
  UI tests. The full gate builds the tests of the measured packages once more for coverage.

## Tests of a line

- **cargo-llvm-cov builds, and LLVM's tools read the coverage of each test.** Both are
  required for coverage reports already. cargo-llvm-cov can run single tests, but then
  it starts Cargo and exports a report of the whole workspace for each of them.
  `cargo-nextest` runs each test in a process of its own as well, but it is one more
  tool to install and does not keep the profiles apart by test.
- **Cargo tells through its runner setting how it starts a test program.** Its
  messages name the programs, but not their folder and environment, such as the
  variables of build scripts and the paths of shared libraries.
- **`Walk` finds the sources**, as in other modules, so that files that
  Git ignores are left out.

## Terminal in the window

- **`alacritty_terminal` 0.26 for the shell and its screen.** It is Alacritty
  without the window: it opens the pseudoterminal, reads it on a thread, and
  keeps the grid, the history, the selection and the modes that programs ask for.
  It has its own pseudoterminals, so `portable-pty` would do the same work twice.
  Crates that only interpret the output, such as `vt100`, leave the
  pseudoterminal and the selection to us. The license is Apache-2.0. The version
  is pinned, because releases change its interface.
- **Its own event loop is not used.** That loop reads the pseudoterminal and changes the
  grid on the same thread, but the program runs beside the files and the grid is in the
  window, which can be another computer. A loop over `poll` of `rustix` reads the device
  there, and the parser of the library takes the bytes in the window.
- **`serde_bytes` 0.11 for the bytes on the way.** Without it a message holds each byte as
  a number of its own, which takes up to twice the space and much longer to write and
  read. It is by the author of `serde`; its license is MIT or Apache-2.0.
- **The rows are drawn with GPUI's text shaping.** gpui-component has no
  terminal. Every character has a cell of fixed size, so that tables and frames
  drawn with characters fit together; the editor component cannot do that and
  would keep an undo history of the output.
- **The application keeps two modifiers together and the function keys.** A shell needs
  a letter with Ctrl or Alt, which are also shortcuts of the workbench. Sending
  both to the program and only the rest to the workbench is a rule that users can
  remember, and Ctrl+` always leads out.
- **Programs run through `cargo run --quiet`, after a build of their own.**
  Cargo sets the variables and the runner that its users expect, and replaces
  itself with the program, which then has the terminal for itself. The build
  before is the usual one, whose messages become problems; in the terminal
  they would only be text, so `build.warnings="allow"` keeps the known
  warnings away there. The other options are the same, so Cargo builds nothing
  twice.

## External terminals

Use Rust's standard process API, the desktop's `xdg-terminal-exec` when
available, and direct COSMIC Terminal and xterm invocation as fallbacks.
These launchers can take an executable followed by separate arguments.
Use the access check of the system, which `retrowork-host` has for files anyway, to skip
launchers the effective user cannot execute.
Use GNU `env -C` inside the terminal so a server can start the child with
the captured directory and toolchain even when its own environment differs.
Reuse Cargo's workspace toolchain facts and the platform's user settings
and works. The managed task runner kills its groups at shutdown, so
`programs::launch` starts the terminal without it: in a group of its own, without pipes,
and reaped by a thread that nothing waits for.

The native test uses Python's standard `pty` module for real PTYs and a recording of
the interactive shell. Its launcher supplies a different environment
before executing the requested child. This keeps the XTEST interaction
independent of any terminal emulator's window placement. A launcher that
accepts only a command string or discards child arguments needs a compatible
user-configured wrapper.

## Cargo project actions and generated documentation

Use the existing Cargo and pinned Clippy tools, Projects task runner and
XTEST harness. Cargo already owns scope selection, diagnostic JSON and
artifact cleanup. Its JSON artifact record supplies the documentation
index even when the workspace configures a different output directory.
Reuse the workspace's `url` crate in the workbench for file URL encoding and
GPUI's desktop URL handler for opening the index after the user chooses
Open Generated Documentation. This avoids rebuilding Cargo's output path,
hand-encoding URLs, or running a separate browser command from the plugin.
The native test stands in for GPUI's existing Linux `xdg-open` launcher to
observe the file URL the workbench delivered without starting a real browser.

## Cargo dependency management

Reuse the project's Cargo executable and the existing Projects task runner,
command confirmation, editor reservations and refresh. Cargo applies its own
dependency resolution and manifest editing rules and writes the workspace
lockfile. Direct TOML edits in the IDE would also need to reproduce Cargo's
registry, feature and lockfile behavior. The native test uses Cargo's offline
directory source replacement so it can exercise updates with newly available
versions. This adds no library or external tool.

## Cargo package creation

Reuse the installed Cargo executable through the platform process runner.
`cargo new` applies Cargo's own name rules, templates, VCS settings and
workspace membership behavior. Use the existing GPUI system folder picker and
workbench dialog to collect input, and Projects discovery to read the resulting
workspace. This requires no new library or tool.

## Local Linux installation

Use cargo-about 0.9 (MIT or Apache-2.0) to resolve the locked Cargo graph,
enforce the license allowlist and render notices for both shipped executables.
It resolves SPDX expressions for the active target and includes license texts.
Parsing Cargo metadata by hand would duplicate that work and could miss the
conditions of a dependency. The installer invokes the installed cargo-about
without a version check and requires strict generation. Private path
dependencies are validated alongside published crates.

Use Bash and GNU coreutils for the prefix layout and util-linux's `flock` to
serialize file changes between installer instances. Holding the prefix
directory open keeps a stable lock without adding a removable lock file.
Use standard XDG desktop entries and icon locations for desktop integration,
with sed for the two layers of launcher escaping. No desktop database tool is
needed for this application launcher. Reuse the package loader and workbench
dialog for installed samples and About. Include links to exact crates.io
source archives in the notices for access to the shipped dependencies'
sources, including the crates under MPL-2.0.

## The application's log of itself

Use [tracing](https://docs.rs/tracing) and
[tracing-subscriber](https://docs.rs/tracing-subscriber) (both MIT). GPUI reports
through the `log` crate and its components through `tracing`, and the subscriber
writes the lines of both. Its default features are off: the file has no colours,
and the levels are read by its own small filter instead of regular expressions. The
times are local ones, for which it uses chrono, as the comments and the Git views do.

tracing-appender starts new files by the hour or day, not by their size, and
writes on a thread of its own, whose last lines are lost when the process fails.
The log is small, so the twenty lines of `LogFile` write each line at once and
begin a new file at 2 MiB.

The report about a failure comes from the panic hook and the backtrace of the
standard library. The release build has line tables for the crates of this
workspace, so the report names their lines. Dependencies have none, which keeps the
executable small. Link-time optimization stays off, because it would make every
build on a user's computer longer.

## Panics in modules

The standard library's `catch_unwind` is enough, since the application unwinds in all its
builds. Modules share memory, so nothing can restore the state of one that panicked. It
stays off until a restart, which is quick and brings everything back. To run each module
in a process of its own would protect more, but views and documents are drawn and edited
through direct calls in each frame.

A failed module still gets the answers it waits for. To drop them left others waiting: a
file was never saved, because the language server module no longer took the formatted text.
Its code can panic again then, which is caught as well.

The functions that a renderer hands to GPUI are guarded one by one. One guard around all of
GPUI would be less code, but GPUI keeps stacks for the window that it draws, and a panic
that goes through it leaves them wrong.

A failed editor hides its documents, too. To go on editing would be worse, because Save
belongs to the module that failed. The text is safe in the recovery files.

## Rust release fixture

Use Cargo's existing path dependencies, build script and `proc_macro` API
to exercise real compilation offline. The sample macro produces a literal
through the standard library, so it needs no parsing dependency or external
packages. Reuse the native runner's private state directory, system picker,
Git and XTEST for the complete workflow. For the Linux-only analyzer failure,
identify the one rust-analyzer child of the fixture application through
`/proc` and signal that PID with the system `kill` command. Scoping the
signal to the application child preserves other workspace sessions and
exercises the real server's exit path without a scripted server or a new
dependency in the test harness.

## Git status

Use [gix 0.90](https://docs.rs/gix/0.90.0/gix/) (MIT or Apache-2.0) for
discovery, linked-worktree handling, both sides of status, branch state and
index blobs. Enable SHA-1, SHA-256, status, blame and mailmap, and serde, because
object ids travel between the window and the place of the files. Its filtered hash
comparison handles raw byte-size changes due to line-ending conversion. The
library provides structured errors, ignore handling and built-in attribute
normalization. Running Git for each refresh would require
a subprocess and output parsing. The git2 crate would add libgit2 and its
credential handling.

Use the Histogram line diff re-exported by gix's blob support. Gix 0.90 pins
[gix-imara-diff 0.3](https://docs.rs/gix-imara-diff/0.3.4/gix_imara_diff/),
the Apache-2.0 fork of imara-diff. Its line hunk API covers the gutter and
avoids adding upstream imara-diff 0.2 alongside the fork. Reuse the platform's
existing tree, status item and gutter contributions. The comparison receives
a Ropey snapshot from the editing session and converts it to text off the UI
thread.

Neither gix nor the diff library finds code that moved, which `git diff
--color-moved` does for whole lines of its output. The review needs the places on
both sides and the words that were edited on the way, so it has a search of its
own over the changes that the diff library finds.

Git is a runtime and test prerequisite. Fixture setup uses the installed CLI to create
commits, linked worktrees and conflicts independently of the reader being
tested. The standard prerequisite script reports a missing executable.

Blame uses gix-blame through gix. It can blame text that is not saved, which
`git blame` does only for a text on its standard input, and it reads a single line
without parsing command output. It cannot be interrupted, so each question of the
pane waits for the end of the one before and skips a line that the caret has left. The lock file holds
gix-mailmap at 0.36.1: 0.36.2 needs a newer gix-actor than gix 0.90 uses, and
the two do not compile together.

The history of a branch is gix's revision walk. Gix has no history of a file or
of lines. `git log -L` has one, but it takes no unsaved text and tells it as a
patch to parse, so the pane has its own walk on top of gix, with the rows moved
through each change as those of comments are.

## Git writes

Use the native Git executable (2.56 on the development host) through the
platform task runner. Git owns repository writes, index locking, attributes,
identity, hooks and signing. Gix remains the read-side library. Reusing the
CLI keeps the user's command-line configuration and avoids maintaining a
second Git implementation or invoking write-side hooks ourselves. Use
`git checkout-index` for confirmed working-tree discards, because a reverse patch
tells nothing about the staged version. To keep validation
and single-path changes atomic, hold Git's real index lock and let native
Git write a bounded private copy before publishing it. A write that has begun
is a work that goes on to its end, and the shutdown waits for that. Use Git 2.56's configured hooks to
record post-index-change arguments through the system shell without running
an executable from the temporary directory. During the private write,
suppress the user's hooks for that event. After publication, Git runs the
original hook set with the recorded arguments. Filter execution and hook
notifications stream diagnostics through the task runner and run without
the deadline used for bounded read queries.
Path lists, indexes, commit messages and files that replace others are temporary
files of `retrowork-host`, which are beside the project, wherever that is.

## Branches and remotes

Reuse native Git and the platform task runner for branch changes, remote
operations, stash and merge or rebase recovery. Native Git applies the
user's remote configuration, credential helpers, SSH settings, locking and
hooks. Continuing a merge or rebase uses Git's prepared message because
the task runner has no terminal editor. Pull runs native fetch followed by
native fast-forward merge because the `git pull` wrapper does not accept
`--no-overwrite-ignore`. The merge command can protect ignored files directly.
Read the per-worktree metadata
location from native Git, and reuse gix only for listing branches in this
workflow. Its reference iterator reads loose and packed refs without parsing
command output. No additional Git library or external tool is required.
gix also counts the commits to push and to pull, because that runs with every
reading of the status and must not start a process each time.

## Editable change review

A review is used to change code, not only to read it. The working side is the
document's own editor, so there is one buffer, one undo history and one set of
language services per file.

The `Diff` component of GPUI Kit draws read-only rows and cannot hold an
editor. A second editor with a merged text would need every edit, selection,
highlight and language position mapped between two texts. GPUI Kit 0.13.0 lets
the owner of an editor put empty rows between its lines and decorate lines
(`SpacerProvider`, `LineDecorationProvider`). That is enough to keep two
editors level and to leave room for removed lines, hidden lines and controls.
Use it, with one read-only editor for the old text and the document's editor
beside it. In one column the removed lines are painted into the room that the
document's editor leaves for them.

Compare lines and words with
[gix-imara-diff 0.3](https://docs.rs/gix-imara-diff/0.3.4/gix_imara_diff/),
which gix already brings in. Its histogram algorithm with Git's indentation
heuristic gives the changes that `git diff` users expect. The platform depends
on it directly, because a review is a view of the platform that any plugin may
fill. `similar`, also in the lockfile, has no such heuristic.

Write staged text with `git hash-object` and `git update-index` instead of a
patch for `git apply --cached`. The review knows both texts, and a patch would
have to be made against an index that may have changed, and fails on files
without a final newline and on lines beside each other. The index entry that
the text was made from guards the write.

A single commit is usually shown as two old versions of its files. Nothing can
be corrected there, and a reader finds mistakes that a later commit repaired.
The review takes the changes of the commit out of the present text instead and
compares with the result, so the files stay open for edits. The merge of texts
in gix could take them out, too. But where a later commit touched a part of a
change it sees a conflict and has to leave out the whole change, for example a
new function because of one line. `without_older` goes line by line and keeps
what is left.

## The line above a text

The `Breadcrumb` component of GPUI Kit draws labels that can be clicked, but none of
them can open a list. The line uses the library's buttons and menus instead.

The indentation tells which declarations are around the caret, not the language
server. So they are there while rust-analyzer loads, for files that belong to no
package and for other languages, and a move of the caret needs no request. Outline
shows what the server says.

## Rust debugging

Use [dap 0.4.1-alpha1](https://docs.rs/dap/0.4.1-alpha1/dap/)
(MIT or Apache-2.0) with its `client` feature. It serializes client
requests and deserializes adapter responses and events, including the
initialize capabilities. Its request type omits the shared message
discriminator, so the transport supplies it at the wire boundary. It also
corrects the names of a breakpoint's hit condition and message, which the library
writes otherwise than the protocol has them.
`emmy_dap_types` would duplicate the types used here. Reuse the platform
process runner and the language client's Content-Length framing rather
than introduce an additional transport dependency.

GDB with its built-in DAP interpreter is the Linux default. Version 18.1 backs
the real-session tests. The Rust toolchain's `rust-gdb` wrapper exposes its
Python pretty-printers for types such as vectors and strings.
[CodeLLDB 1.12.1](https://github.com/vadimcn/codelldb/tree/v1.12.1)
supports stdio and ships Rust-aware visualizers for standard library types.
Its launch configuration is supported and remains untested on the development
host. Stepping operates at the source level.
The bundled GDB interpreter covers the required workflow without
`lldb-dap` or an additional installed adapter.

A script that the plugin gives to GDB (`debugger/values.py`) builds on the
printers of the toolchain, because these are not enough for the panes:

- A struct, an enum and a reference have only a type or an address there. The
  script asks GDB for the whole value in one line, limited in depth and length,
  and shows the fields of an enum's variant and of a reference's target below it.
- GDB lists each item of a collection to count them, and the toolchain's printer
  for hash maps looks at each slot. With 50,000 entries in a map that took
  4.7 seconds at every stop. The script reads items when they are asked for and
  reads the slots of a hash map in blocks, which takes 20 milliseconds.
- GDB reports no variables at all when one of them, not set yet, cannot be read.
- GDB cannot evaluate an index into a vector or a map, a comparison with a string
  or a variant, or a method such as `len()`, of which a program seldom has a copy
  that GDB could call. The script replaces these parts by their values and leaves
  the rest of an expression to GDB.

A second script (`debugger/breakpoints.py`) decides when a breakpoint counts. Rust
compiles a `println!`, the head of a loop or a line with closures to several pieces
of code. GDB stops, checks the condition and counts at each of them.

- The line counts once each time the program comes to it. The script finds that out
  by the pieces where the same call of a function has been before.
- A condition can name the variable of a closure, although the line begins outside
  of it. The place where the name is unknown is left out.
- GDB turns off a condition with an unknown name without a word when it was set
  before the start. The script stops the program and reports the reason.
- GDB writes the values of a message as addresses and types. The script uses the
  printers of the panes, and sends the parts so that the plugin shortens the names.

A third one (`debugger/steps.py`) decides which GDB commands one step takes:

- `skip` keeps steps out of the standard library, since most lines of Rust call
  it, for example to dereference an `Rc`.
- GDB leaves a closure into the library that has called it. The script goes on to
  the next closure of the same function, or finishes the library's functions.

A fourth one (`debugger/versions.py`) makes up for what versions before 17 do in another
way, since containers and other computers have the GDB of their system:

- GDB 15 starts a program before it has its breakpoints, and refuses new ones while the
  program runs, although it can set them.
- GDB 15 and 16 fail when they are asked for more values than there are, and need a shell
  to give a program an argument with a space in it. The shell stays off elsewhere, because
  some shells drop variables with unusual names.

GDB 17.2 shows some variants without data as another one, such as `None` of an
`Option<char>` as `Some`. It does so without the scripts, too. Versions before 14 do not
have the protocol, and RetroWork says which one is needed.

The scripts replace functions of GDB's Python code for the protocol, which has no
settings for this. Where GDB has other functions there, a script fails to load
and GDB works in its own way.

What GDB itself writes goes to its log, which leaves the console to the program.
Watches are evaluated as for a tooltip, which GDB does without calling functions:
a call at each stop would run the program, and GDB would report another stop.

Use Cargo's existing JSON artifact stream with `test --no-run` for test
debugging. Cargo owns target selection and executable naming, including
custom artifact directories. The standard libtest `--exact` argument
limits execution to the selected case without another test runner.

Use the Linux process filesystem and the existing `rustix` process API
for the current effective user. Procfs exposes process names and start times
directly, avoiding a `ps` subprocess and a process enumeration dependency.
Reuse the workbench's filterable table for selection and GDB's built-in DAP
attach and disconnect requests for process control. Test fixtures use the
existing Python 3 prerequisite to call Linux `prctl` for a deliberately
denied attach and then authorize tracing by the runner and its descendants.

Threads, frames, variables and watches use the workbench's own tree, like the
projects and the outline. The tree of `gpui-component` shows only a label, keeps
its own state of what is open and has no place for a value in its own colour.
Rows of values are known by the names that lead to them, since adapters forget
their references when the program goes on. The names of modules are left out of
types and values, and the tooltip has the whole type. GDB interprets DAP REPL
input as CLI commands, so the console
requests expression evaluation in the selected frame using DAP's
`variables` context.

Use Python 3 for scripted fake adapters.

RetroWork starts itself once more as the supervisor of a debug adapter
(`crates/host/src/supervisor.rs`). It starts the adapter in a session of its own, asks
Linux to give it all orphans among its descendants, and ends them when the adapter has
ended, also when a debugged program has started another session. This was a script in
Python before; then a remote computer or a container would have needed Python too. The
crates `rustix` and `signal-hook`, which the workspace had already, offer the calls. Child
adoption for the whole of RetroWork is no option: programs may leave a daemon behind on
purpose, and what is adopted has to be reaped.

## Process package cleanup

A process package runs in its own process group, as every tool does. When its
leader exits, the group is killed before the leader is reaped, which keeps the group
ID reserved until signalling is done. This also covers helpers that still hold the
protocol pipes, and it retains the package's two-pipe protocol.

`crossbeam-channel` waits for requests, the output of the process and the deadline
together, so nothing polls.

## Search libraries

Status: disposable prototype implemented, 2026-11-18; performance acceptance pending.

The first Search plugin finds files only. Use the high-level
[Nucleo](https://github.com/helix-editor/nucleo) crate for fuzzy matching and its
background workers. It is used by Helix and provides Unicode-aware matching.
It is an in-memory candidate matcher, not a persistent full-text index.
Use [ignore](https://docs.rs/ignore/latest/ignore/) for ignore
rules. Keep project ownership and relative paths attached to candidates.
Do not implement a matcher, ignore parser or indexing engine locally.

### Going through folders

**Decision, 2026-12-28.** `retrowork_host::files::walk` goes through folders. `ignore`
0.4.34 still reads and matches the rules, and nothing else.

The walker of `ignore` calls `std::fs` itself, like `walkdir` that it is built on, and
neither can be given other files. RetroWork reaches files only through `FileSystem`, so
that they can be in memory in a test.

Ours has less than 300 lines, as it needs only what the modules use: folders in the order
of their names, no links, a depth, a test for each entry, and the rules of `.ignore`,
`.gitignore` and the exclude file of a repository, also of a linked worktree. Rules count
across the borders of repositories. The settings of Git for the user do not count, so the
same files are left out on every computer. Six modules had set up the other walker for
this, each in its own words.

For later persistent text indexing, the leading Rust candidate is
[Tantivy](https://github.com/quickwit-oss/tantivy): an embedded, MIT-licensed
engine with incremental and multithreaded indexing, memory-mapped indexes,
ranked retrieval and field filters. This is a fit recommendation, not a claim
that it is the fastest engine for our workload.

Source-code search needs more than word search. Tantivy's
[RegexQuery](https://docs.rs/tantivy/latest/tantivy/query/struct.RegexQuery.html)
matches indexed terms, not arbitrary spans of original source. Its built-in
[NgramTokenizer](https://docs.rs/tantivy/latest/tantivy/tokenizer/struct.NgramTokenizer.html)
does not preserve ordinary positional relationships between grams. Verify
substring, punctuation, short-query and line-location behavior before adopting
it for content search; do not assume its default analyzer supplies IDE semantics.

Alternatives reviewed:

- [Zoekt](https://github.com/sourcegraph/zoekt) already implements indexed
  substring and regex code search. It is written in Go; adopting it introduces
  a separate runtime/process integration instead of an embedded Rust library.
- [SQLite FTS5](https://sqlite.org/fts5.html#the_trigram_tokenizer) supplies a
  ready-made substring index and is a serious simplicity alternative if a C
  dependency is acceptable. Trigram full-text queries have a minimum length
  of three Unicode characters; some patterns fall back to scanning.

No performance runs were made. With exclusive host access, compare cold and
warm queries, initial indexing, single-file changes, deletion/rename, memory
and disk footprint on real source trees before making performance claims.
The file-finding milestone does not add a full-text engine dependency.

### File finder

`plugins/file-finder` is the bundled File Finder module. It grew out of a
disposable experiment that checked the libraries below against real trees; the
experiment is gone. The lockfile resolves Nucleo 0.5.0, ignore 0.4.34, notify
8.2.2.

**Decision.** Use Nucleo for fuzzy matching, `ignore` for ignore
rules, and `notify` for changes. They cover matching,
ignore parsing and platform notifications without a custom search engine. This
is not performance approval and does not select Tantivy for content search.

How the plugin uses them:

- Nucleo owns matching and cannot delete one item. The worker keeps a sorted
  per-project file set and fills the matcher from it. Additions are injected;
  removals restart the matcher and refill it from memory, never from disk.
- A project is walked once. File changes arrive as paths, and each
  path is read again by walking only that path: whether ignore rules hide it or
  a directory above it comes from the rule files (`.ignore`, `.gitignore`, the git
  exclude file, including the common one of a linked worktree) with the walker's
  precedence and no repository boundary, so no sibling is listed.
  Every project that contains the path is updated. An ignore-file change, or
  lost events, reads the affected project again. Global git configuration is
  not read, so the same files are hidden everywhere. Notify's own events are used
  directly: debouncers drop the event kind, and opening or reading a file is
  reported as an access event, which would otherwise look like a change and
  start a rescan of every project in a loop. Access events are discarded, and
  the worker waits a short quiet period before it applies a burst of changes.
- Directories are watched individually, only the ones the walk lists, up to one
  per allowed entry, each watched before it is listed so that a file created
  during the walk is not missed, plus the directories whose rule files apply to the project from outside:
  every directory above its root and the directory of each git exclude file, so
  that editing a parent's `.gitignore`, `.ignore` or exclude file is seen. Their
  number is bounded by the depth of the root, and events for other files there
  are ignored without touching the disk. Overlapping projects share a watch until the last one
  closes. Ignored trees and build output hold no watches, and events inside them
  are dropped.
- Nucleo's cancellation path and destructor can wait for a worker, so the matcher
  lives on the worker thread; the UI copies at most 200 finished results.
- Notifications alone cannot drive the matcher: a callback can arrive just before
  its worker releases the lock. The worker also polls every 16 ms while a match
  is running and sleeps otherwise. Repeated empty/nonempty transitions are tested.
- Candidates keep their project; a candidate must be among the latest completed
  results, its project must still be open, and a worker thread must confirm the
  file is still a file inside the project before it opens. The project is checked
  again when that answer returns.
- Generated files come from explicit project metadata (`generated` roots in
  `.retrowork/project.toml`), never from a directory name. Inclusion still
  respects ignore rules; build output (`target`), `.git` and `.retrowork` are
  never listed. Language-provider classification of generated sources and searching
  ignored generated roots remain later work.
- Limits are resource safeguards, not measured budgets: 100,000 entries per walk
  and in the catalog, 32 MiB of relative paths, depth 64, 200 results, 1,024
  query characters.
- Refresh reads everything again if notifications are lost. This does not prove
  every operating-system overflow mode.
- Native checks on nested Xwayland can receive desktop modifiers on a shared
  host. A captured trace showed `super-r` instead of `r`. Use an isolated
  virtual display for repeatable functional acceptance; the same native workflow
  passed with Xvfb and llvmpipe. This does not replace later GPU performance tests.

The resolved crates declare Nucleo MPL-2.0, ignore Unlicense OR MIT, notify
CC0-1.0. Preserve dependency
licenses/notices when packaging; the plugin does not copy their source.
No comparative benchmark or memory measurement has been performed. Retain the
existing performance suspension until exclusive host access is available. With
it, measure initial indexing, single-file changes, event bursts from builds,
deletion and rename on large source trees.

## Project text search

Use ripgrep's `grep-searcher` 0.1.18, `grep-regex` 0.1.15 and
`grep-matcher` 0.1.10 (Unlicense or MIT). The editor's existing find
matcher operates on a single loaded document. The ripgrep libraries
provide buffered binary detection, line numbering and match offsets
for scanning project files while also accepting editor snapshots.
Go through a project like the File Finder does, and use the override
matcher of `ignore` 0.4.34 for the user globs. One thread finds the files
and four search them, because that is what takes the time. Scan on demand
and defer an index until measurements justify
its storage and update costs. No new external tool is required.

The search is a pane and not a document. As a document it was hidden behind each
result that it opened, so going through the results meant going back to it every
time. Its list is the one of Find References, drawn by the workbench like every
other tree, which replaced a native renderer of the demo application.

### Replace in Projects

- Project replacement uses the existing `ignore`, `grep-searcher` and
  `grep-regex` scan. Captures come from the match that supplied the preview
  range, preserving the scan's byte ranges, CRLF handling and whole-word
  semantics.
- Project replacement shares the editor's bounded
  `regex_automata::util::interpolate` expansion in place of calling
  `regex::Captures::expand` directly. The regex crate uses the same expansion
  routine, but its public capture type would require matching again. The
  shared routine can also enforce the memory limit before copying a capture.
- The list of matches is the preview: each line shows its old and its new text.
  A diff of each file beside it said the same again and took the room of the
  list. The check boxes are those of every tree. There are no new dependencies
  or external tools.

## UI stack: GPUI through GPUI Kit 0.13.0

Status: accepted for the foundation, 2026-11-17. Moved from 0.10.0 to 0.13.0
on 2026-12-24.

**Decision.** Use GPUI through the `gpui-kit` crate, pinned to `=0.13.0`
(imported as `gpui`). It brings the matching GPUI snapshot `gpui-pre =0.3.16`,
`gpui-base` and `gpui-component` 0.13.0, all Apache-2.0. `Cargo.lock` is
committed and every gate uses `--locked`. Its file watcher, `notify` 9, brings
`xxhash-rust` under the Boost license (BSL-1.0). That license is permissive
and asks for no notice in binaries, so the license list accepts it for this
one crate.

**Why 0.13.0.** Since 0.12 the editor can show blank rows beside a line
(`SpacerProvider`), fill whole rows (`LineDecorationProvider`) and tell where
a row is drawn (`row_bounds`). Two editors need these to stay level with each
other while one of them is edited, which change review depends on. Versions 1.0
and 1.1 have the same interfaces, but cannot be locked together with the
embedded rust-analyzer crates: Cargo also resolves the kit's web backend, which
is never built here, and it needs `unicode-properties` 0.1.3 where those crates
need 0.1.5.

**Why.** GPUI is the toolkit chosen for the project. GPUI Kit pins a GPUI
snapshot together with a component library tested against it, and ships a
UI test harness that dispatches real pointer and key events through GPUI's
hit testing and focus. The official `gpui` crate on crates.io (0.2.2) is
much older than the snapshot the components need.

**Checked by building and running, not only by reading.**

- The pinned set resolves and builds on Fedora 45 with Rust 1.100.0. It does not
  build with an older one, because GPUI uses `std::mem::DropGuard`.
- GPUI on Linux links `xkbcommon-x11`; the development package is required.
- The demo runs as an X11 client of a nested Xwayland and renders with Vulkan.
- XTEST input reaches GPUI windows and the X server returns rendered pixels
  for screenshots.

**Used from the kit.** The text input (`Input`, `InputState`) for the filter
field, the theme, and the `gpui::assets::AllAssets` icon bundle. The
application registers the bundle at startup so component controls can load
their icons, including the command palette's search icon. Menus, tabs, tree,
table and docks are drawn by the workbench with plain GPUI elements, because
each needs a stable semantic id and a NetBeans-like look. Replacing them
with kit components later is possible.

Projects, Git Changes, Search and Find File use the pinned
`gpui-component` `Icon` component. The existing kit's Lucide catalog
has dedicated package, target, module and generated-source glyphs beyond
the default component bundle. Registering the full kit catalog also
supplies the controls' existing icons through the same asset source.

The trees use the kit's `Checkbox`, with its state for a part, and the kit's
scrollbar. The message field of Changes is its `Textarea`, which grows with
the text. The kit's own `Tree` stays unused: its rows cannot hold a check box,
buttons or several lines, and it keeps the open folders and the selection to
itself, which the providers and the session decide here.

**Accepted risks.**

- The GPUI snapshots are published by one person's crates.io account and
  change often; an upgrade is a deliberate change of the pinned set, followed
  by `bash scripts/check.sh`.
- GPUI needs a Vulkan driver (software lavapipe works).
- No Zed editor code is used or copied; the workbench is written against
  GPUI's public API.

## Rust version

Status: accepted, 2026-12-26.

**Decision.** `rust-toolchain.toml` names one version of Rust, now 1.100.0, and the
components that the build, the checks and the editor need. rustup installs them in
every checkout. `rust-version` in the workspace manifest names the same version, so
that Cargo tells it to those who build without rustup.

**Why.** All checks run on one computer, with one version of Rust. Only this version
is known to work. When GPUI Kit 0.13.0 began to need Rust 1.100, the checks passed,
but with an older version the build failed inside of a library, which does not
declare what it needs. `stable` is no answer: it can be older than what a library
needs, or newer than what was checked. A lower minimum would need a second build
with that version in every check.

**Accepted cost.** rustup keeps this version beside `stable`, also when both are the
same. A new version of Rust is a change of both files, followed by
`bash scripts/check.sh`.

## Native UI testing route

Status: accepted, 2026-11-17.

**Decision.** Native tests start a private nested Xwayland with its own
authority cookie, run the demo as its X11 client, send input with XTEST and
read screenshots back from the X server. The application is observed through
an opt-in Unix socket that exposes element snapshots and the trace, and
writes an exit report when it quits.

**Why.** It drives the shipped executable through the operating system's
input path without touching the user's desktop, needs only Xwayland (already
present in Wayland desktops), and fails clearly when unavailable. Wayland
compositors offer no standard input injection, and no headless Wayland
compositor was installed.

**Limits.** The test server has no window manager; the runner gives the
window keyboard focus itself. Native Wayland windows, input methods and
accessibility are not covered.

## Plugin tiers

Status: accepted, 2026-11-17.

Bundled Rust modules, declarative packages and process packages share one
manifest and dependency model but differ in trust: bundled modules are
compiled in and fully trusted; declarative packages carry no code; process
plugins run out of process behind a bounded, deadline-enforced protocol. The
process protocol is an early experiment to prove the route for independently
built plugins before the APIs settle; it is not a stable API.

## Cargo configuration and test results

Status: accepted, 2026-11-21.

**Decision.** Cargo's profile, features, target triple and extra arguments
come from the active build configuration (see
[Build and run configurations](#build-and-run-configurations)); the earlier
Cargo view and its per-action options were removed. Typed program and test
arguments are split with [shlex](https://docs.rs/shlex), which follows POSIX
shell quoting and was already in the dependency tree; the arguments then
reach Cargo as separate argv entries, never through a shell.

Test results are read from the stable human-readable output of the Rust test
harness and Cargo's `Running` and `Doc-tests` lines. The harness's JSON
format (`--format json`) needs a nightly toolchain or `RUSTC_BOOTSTRAP`, and
cargo-nextest is an extra tool; neither is assumed. No maintained crate parses
the stable format, so the Cargo plugin reads only the lines it documents and
leaves the rest as plain output. Cargo writes its `Running` and `Doc-tests`
lines to standard error and the harness writes results to standard output,
and two pipes keep no order between them, so a result could be filed under
the next suite. Test runs therefore set `ProcessSpec::merge_output`: both
streams share one pipe and arrive in the order they were written. Test Results then says where results are
missing: a suite with no recognized results, counts that differ from the
suite's own summary, announced tests without a result, and runs that stop.

A place is known for failures (from the panic message) and for documentation
tests (from their names). The place of any other test is read from the sources
when the user opens it. rust-analyzer could name it, too, but only while it
runs for this project, and through a list of all runnables of a file that has
to be known first.

**Limits.** With
`--nocapture` and one test thread, a result printed after the test's own
output is not recognized and is reported as missing. Reruns replace the
run's test-name filters with the chosen names (the harness runs a test that
matches any filter) and keep its other harness options. They select tests
with `--exact`, except when a documentation test is chosen, because the
harness cannot match those exactly; such a rerun may also run tests whose
names contain the chosen one. A suite's target is found from the executable
name and source path in Cargo's `Running` line; when two targets match, as
for same-named integration tests in two packages, the suite has no target
and its tests can be rerun alone only when their names are unique in the
run. Documentation tests have no target of their own. Configurations are not
saved across restarts.

## Projects and build-tool providers

Status: accepted, 2026-11-18.

**Decision.** Project support is split into a build-tool independent
Projects module and one pure `ProjectProvider` per build tool. The module
owns the UI, the single running task, output, problems and source viewing;
a provider only describes tool invocations (discovery and the standard
actions Build, Run, Test on a project, unit or target) and interprets output
lines into text and diagnostics. Processes are run by the platform's task
runner, never by a provider.

**Why.** Every provider then gets the same streaming bounds, cancellation,
state reporting and tests, and a provider can be tested without processes or
UI. Cargo is the first provider; nothing in the workbench or the Projects
module refers to Cargo.

**Limits.** Providers are Rust code in bundled modules; packages cannot
contribute one yet. One task runs at a time. Discovery uses
`cargo metadata --no-deps`, which needs no network and executes no project
code; builds of projects with dependencies may need the network, and Build,
Run and Test execute project code (build scripts, procedural macros, the
program, its tests).

## Typed Cargo workspace metadata

Use `cargo_metadata` 0.23.1 (MIT) for Cargo's workspace and dependency
graph. It models target kinds, default member IDs, renamed and conditional
edges, and resolved features. The previous workspace parser read fields
from untyped JSON and would need a separate implementation of the graph
schema. Keep the existing platform task runner for timeouts, cancellation,
toolchain selection and output limits. The library adds `camino` and
`cargo-platform` (both MIT or Apache-2.0) transitively for paths and
platform conditions. No external tool is added.

Use the existing Cargo executable to resolve offline with a lockfile. This
keeps discovery independent of network availability and leaves the lockfile
under the user's control. File Finder and workspace edits use the discovered
source roots without walking the registry or Git caches.

## Settings

Status: implemented, 2026-11-22.

**Decision.** Settings are typed values that modules register with the
platform. They are read from a user TOML file and from the active project's
`.retrowork/settings.toml`, in that order of increasing precedence over the
defaults, and the Settings document shows them.

- **Reading: `serde` with `toml` 0.8.** Both were already used for
  `.retrowork/project.toml`. A file is parsed into a `toml::Table`; each value
  is deserialized into the setting's Rust type with `toml::Value::try_into`, so
  type errors carry `serde`'s reason. No schema library was added: the Rust
  type and an optional check closure are the schema.
- **Writing: `toml_edit` 0.25 for the places.** The Settings page and commands
  change one value of the user's file. `toml_edit` tells where the value stands,
  and only these bytes change, so comments and layout stay. The project's file is
  shared, and is changed only in the editor. A missing file is created with
  comments that describe every setting.
- **The page: the form of the workbench.** The component library has a settings
  layout, whose search field and values cannot be reached from outside. Its
  controls are the same as those of the form that build and run configurations use,
  which also reports refused values, so the page is an ordinary view with that
  form.
- **Live reload: `notify` 8.2.** Already used by the Editor and File Finder;
  the platform now depends on it too. The folders holding the files are
  watched non-recursively, which also sees atomic replacement. Events are
  coalesced into one pending read on the UI thread.
- **View: GPUI Kit's `setting` module (gpui-component).** The
  `Settings` layout gives the sidebar, groups, item layout and the search
  filter; values are drawn as read-only `SettingField::render` elements with
  the source and restart notes. Its editable fields are not used, because
  editing goes through the file. The layout keeps its search field private, so
  tests locate it by an observed region over the sidebar header, which the
  view sizes explicitly.
- **Precedence across projects.** With several projects open, the active
  project's file applies; merging the files of all open projects would make
  one project's settings change another's behaviour.
- **What belongs in settings.** Configuration a person writes. Machine-local
  state (open documents, active configurations, machine paths of run
  configurations) stays in the existing state files and is not duplicated;
  `user_only` keeps per-person settings out of shared project files. Settings
  files are not a place for secrets, and the created files say so.

- **Restart and projects.** Values of settings that need a restart are fixed
  when the files are first read, before any project opens, so a project value
  could never take effect. Such settings are therefore user-only, and a
  project file that sets one is rejected with that reason.

**Limits.** Settings have their defaults while modules activate. A setting
read only at start-up reports a newer value as pending until restart, and can
be set only in the user file. A file reread after the active project changed
has no earlier valid values, so an invalid one applies nothing. Files are read
on the UI thread, bounded to 1 MiB, and only if they are regular files. While a
settings folder is missing, its nearest existing ancestor is watched.

## Keyboard shortcuts

Use GPUI's existing key bindings and context predicates for command dispatch.
It already resolves focus, key precedence and action propagation, including
the editor's widget bindings. Use the workspace's `toml` crate for the user
map because the settings files already use it and it handles TOML syntax and
types. Parsing each single-line assignment with that crate allows recovery
after a syntax error. A whole-file parse would reject subsequent valid
entries. Reuse the settings watcher and bounded file reader to handle atomic
replacement, deletion and re-creation without introducing a second watcher.
The existing XTEST runner and GPUI test platform drive the same scenario.

New keys are chosen by pressing them. A dialog says what they run now, and the
keymap file stays the one place that holds the result: the dialog replaces the
lines about its command and leaves the rest alone. An assigned chord is taken
from the commands that have it by default, because the user was told so; only
two lines of the file with one chord are a conflict.

`toml_edit`, already used by Projects for `Cargo.toml`, writes a single setting
into the settings file, because it keeps comments and order. `toml` alone would
write the file anew.

## Editor and appearance settings

Status: implemented, 2026-11-22.

**Decision.** Font, indentation and theme are ordinary settings
(`editor.font-family`, `editor.font-size`, `editor.tab-width`,
`editor.insert-spaces`, `workbench.theme`, `workbench.scale`), so they use the
shared settings files, validation, precedence and live reload. The editor
reads them for each document; the workbench reads the theme.

- **Theme: gpui-component's theme (already a dependency).** The
  workbench calls `Theme::change` for light and dark and
  `Theme::sync_system_appearance` for `system`, and watches
  `Window::observe_window_appearance` to follow the desktop. Its two bundled
  themes, including their syntax highlight themes, are used as they are. The
  workbench's colour helpers now read that theme instead of fixed light
  values; a per-frame copy in a thread-local avoids passing a context into
  about two hundred drawing calls.
- **Desktop accents.** GPUI reports changes in light and dark mode but does
  not expose the accent. For COSMIC Auto on Linux we use `ashpd` 0.13, the
  same XDG portal client and async runtime GPUI already uses. This lets us
  read and follow the colour without polling, invoking a command or parsing
  a desktop's private files. The workbench and terminal share the same
  contrast calculation. The fixed desktop palettes use GPUI theme files and
  need no desktop service.
- **Theme files: the component library's format.** `ThemeSet` and `Theme::apply_config`
  read and apply them, so the library's published themes work and RetroWork has no
  format of its own. `ThemeRegistry::watch_dir` is not used: it creates the folder,
  needs a second file watcher beside that of the settings, puts errors only into the
  log and applies a theme itself, without the chosen scale. The settings service
  watches the folder instead.
- **Scale: the library's text size.** The library has no scale factor, and GPUI sets
  that of a window only in tests. But the sizes of its controls are multiples of the
  text size, so the workbench sets that and takes its own sizes from the same number.
- **Indentation in the editor: the widget's `set_tab_size`.** The editor
  widget already inserts a tab or spaces for Tab and after `{` from its tab
  size, so the integration is one call per change, with no custom key
  handling.
- **`.editorconfig`: `ec4rs` 1.2 (Apache-2.0).** It implements the
  EditorConfig file search, `root = true`, section globs and the
  `indent_size = tab` fallbacks, which would otherwise be a second parser to
  keep correct. The 2.0 release candidate was not chosen because the task
  pins 1.2 and 2.0 is not final. It was chosen over `editorconfig-rs`
  bindings and hand parsing because it is pure Rust, small and returns
  typed properties. RetroWork does the file lookup itself and hands each
  file's text to ec4rs's `ConfigParser`, because `properties_of` opens every
  ancestor `.editorconfig` with a blocking open and no size limit, which a
  FIFO or a huge file would turn into a frozen window.
- **`rustfmt.toml`: `toml` 0.8 (already a dependency).** Only `tab_spaces` and
  `hard_tabs` are read from a parsed table. The nearest `rustfmt.toml` or
  `.rustfmt.toml` in the file's folder or above it is used, as rustfmt does,
  and `rustfmt.toml` wins in one folder. Calling `rustfmt --print-config`
  was not chosen: it needs the tool installed, starts a process per file
  and also merges settings that do not concern indentation.
- **Precedence.** `rustfmt.toml`, then `.editorconfig`, then the settings,
  for each of width and tabs separately. For Rust files rustfmt.toml is what
  `cargo fmt` enforces, and rustfmt ignores `.editorconfig`, so it must win
  for the editor to agree with the formatter.
- **Where the files are read.** Beside the files, with the source. Each `.editorconfig`,
  `rustfmt.toml` and `.rustfmt.toml` is opened without blocking and must be a
  regular file of at most 64 KiB, or it is ignored with a warning in Output.
  Reading happens when a document loads, reloads or changes its name, and when an indentation file
  is saved in RetroWork; the result is cached because documents are asked
  for their content every frame. A change by another program is not noticed
  until the document loads again. Watching the files would add one watch per
  folder tree for a rare change.
- **Fonts.** The font family is passed to the text style of the editor; GPUI
  falls back to another font when it is not installed, so no font enumeration
  was added.

**Limits.** Only light, dark and system exist; values are edited in the
settings files. A real desktop appearance switch is followed through GPUI but
was not exercised in the native session. Only indentation is taken from
`.editorconfig` and `rustfmt.toml`.

## Build and run configurations

Status: accepted, 2026-11-21.

**Decision.** Named build and run configurations are part of the Projects
contract; the build settings inside a build configuration belong to the
provider. The shared ones are `[[build]]` and `[[run]]` tables of the existing
`.retrowork/project.toml`, read with the existing `toml` and `serde` reader.

- **Writing: `toml_edit` 0.25.** Writing the file back with `toml` would drop
  comments and reorder what people wrote by hand. `toml_edit` keeps both; the
  dialog changes only values that differ and keeps the table of a renamed
  configuration. It is used without its serde feature, with the `parse` and
  `display` features only; the version was already in the dependency tree.
- **Missing targets.** Branches have different targets, so a run configuration
  whose target is missing is valid and stays in the set, and only launching it
  is refused. Leaving it out would delete it with the next write.
- **Checking names.** Features are checked against `cargo metadata`. Cargo
  metadata has no profiles or targets, so profiles are the built-in ones plus
  the `[profile]` table of the workspace manifest, which is where Cargo reads
  custom profiles, and target triples come from `rustc --print target-list`,
  which runs once when a project opens. A configuration with a target triple
  that cannot be checked is refused rather than guessed. Profiles that only
  `.cargo/config.toml` defines are not offered.
- **Cargo options.** An explicit profile is always passed, `dev` as
  `--profile=dev`, because without it `cargo test` uses Cargo's `test`
  profile. Extra Cargo arguments may not set what the settings or the
  planner own (`--profile`, `--release`/`-r`, `--features`/`-F`,
  `--all-features`, `--no-default-features`, `--target`, `--manifest-path`,
  `--message-format`, `--color`, `--`), in any of Cargo's spellings; the
  error names the setting to use instead. `default` is a valid feature only
  for a package that declares it, and is not offered as a choice.
- **Working directory of a run.** Cargo runs a program in its own working
  directory, so Run starts Cargo in the configured directory with
  `--manifest-path`. Cargo starts test executables in their package's
  folder whatever its own directory is, so Test keeps Cargo in the workspace
  and passes `--config=target."TRIPLE".runner=["env","-C",DIR]`, which
  starts each test executable in the directory. TRIPLE is the
  configuration's target triple, or the host triple that `rustc -vV`
  reports when the project opens; if neither is known, the test is refused
  with the configuration's name and the reason. The command always names
  TRIPLE with `--target`, so such a test run builds for the build
  configuration's target, or the host when it names none: a target set
  only in Cargo configuration (`build.target`) or `CARGO_BUILD_TARGET` is
  not used for it, and its artifacts go under `target/TRIPLE/`. To test
  another target there, set it in the build configuration. A runner for the exact
  triple takes precedence over `target.'cfg(..)'.runner` settings, where a
  second `cfg` runner would make Cargo refuse to run. For that run the
  user's own runner is replaced, not combined: the `directories` fixture's
  `cfg(unix)` runner starts the test without a run configuration and does
  not start it with one. Building with `--no-run` and launching the
  executables ourselves was not chosen: it would bypass Cargo's test
  listing, output order and doc tests. Limits: the user's runner is not
  used for such runs, `env -C` needs GNU coreutils 8.28 or later, and doc
  tests still run in the package folder.
- **Dialog and selectors: gpui-component 0.10.** The dialog is the
  library's modal `Dialog`; it hosts the view's content, which reuses the
  workbench's tree and text field rendering. The toolbar selectors are the
  library's `Button` with `DropdownMenu`, whose items carry the automation
  probes. The platform describes them without toolkit types: a view docked at
  `ViewLocation::Dialog`, and commands with `CommandDefinition::choices`,
  which menus show as marked items.
- **Local state.** The active choices, environment values of this machine
  and absolute working directories live in the application's state folder,
  one TOML file per project named by the SHA-256 digest of its root, using
  `sha2`, which was already a dependency for recovery digests. They never
  enter the shared file, and the dialog marks every value `[shared]` or
  `[this machine]`.
- **Rust analysis.** rust-analyzer is reconfigured by restarting it with new
  initialization options, which the language server module already does
  with open documents and unsaved text. Restarting only servers whose
  options changed keeps switches between equivalent configurations free.

**Limits.** The dialog edits one value at a time through a tree and a text
field rather than a form. File reads and writes are bounded to 64 KiB and
happen on the UI thread. Ninja has no build settings, so its projects have no
configurations.

## Cargo launch manifest selection

Cargo launch preparation uses the existing TOML parser and the `glob`
crate already in the lockfile to expand workspace member patterns. This
lets the IDE offer to save an open member manifest before
running Cargo metadata, which requires every member manifest to parse.
The worker expands declared patterns before normalizing matched paths,
as Cargo does, and applies Cargo's literal directory exclusions. It checks
open and pending document paths and follows saved in-workspace path
dependencies until it reaches a manifest with unsaved edits or a write in
progress. Saving those manifests allows the next pass to use the updated
dependencies. Manifest reads and retained paths are bounded.

## Cargo workspace roots for Rust analysis

The Cargo adapter uses the existing Cargo executable with
`locate-project --workspace --frozen`. Cargo applies its workspace member
globs, exclusions, nested roots and `package.workspace` paths. The
nearest manifest alone identifies a package, and `cargo metadata` returns
package and target data the language server does not need for routing.
The adapter reuses the platform's cancellable subprocess capture and
process-group cleanup. This change adds no dependencies or tools.

## Resizable docks and the saved layout

- **Resizing: the `resizable` module of gpui-component 0.10.** The docks and
  the two panes of the left dock are `resizable_panel`s in `h_resizable` and
  `v_resizable` groups. The library owns the divider's hit area, cursor, drag,
  size limits and its look; the workbench only passes sizes in and measures
  the docks when a drag ends. It does not read `ResizableState::sizes()`
  there: when the last pointer move leaves the divider in place, the library
  resets that list to the previous frame. No second library was added. The
  dock panels are `fixed`, so a window
  resize keeps their size. A hidden dock is left out of its group, and the
  groups' identity includes a counter that changes whenever a command or a
  restart changes the layout, so the library measures again from the new sizes
  instead of keeping the positions of a group of another shape.
- **Not used: the `dock` module of gpui-component 0.10.** Its `DockArea` owns
  the tab strips, the panels as entities, tab dragging and its own saved
  layout. The workbench docks views that modules contribute as data, draws
  their tabs itself with stable semantic ids that the UI tests and the control
  coverage gate rely on, and saves the active view with the session. Using
  `DockArea` would mean a second description of every view and tab, a
  `Panel` entity per view that cannot reach the workbench's content rendering,
  and the loss of those ids. The part that matters here, resizing, is the
  `resizable` module the dock itself is built on. Dragging tabs did not change
  this: the toolkit's own drag and drop does it in one small file, and where a tab
  goes stays a command that works without a window or a mouse.
- **Four places, any order.** A view is registered for a dock and the user can put
  it into another one. The layout keeps only what differs: the dock of a moved
  view and the order of a dock whose tabs were arranged. So a new module's view
  appears where it was registered for, and one whose module is missing comes back
  to where it was put. A hidden dock has no tabs to aim at, so its place is drawn
  over the edge of the documents while a tab is carried.
- **Profiles keep a whole arrangement each.** Sharing the places of panels between
  profiles, with exceptions, would need rules nobody can predict. A profile that
  is used for the first time takes over the sizes of the docks, so a debug session
  does not make the text jump.
- **A profile follows a command, not an event.** The debugger offers its profile
  for as long as Stop is possible. So the profile cannot be left behind by a
  session that failed to start or crashed, and other modules get the same with one
  line.
- **The user's profiles are settings.** What they look like at first is written to
  the settings file, which people copy to other machines and keep under version
  control. How they were left is session state.
- **The panel that commands act on** is the one in front of the dock that was
  used last. Naming every panel with every place would add about eighty lines to
  the command palette.
- **One popup for every menu: `PopupMenu` of gpui-component.** The menu bar, the
  status labels, the context menus and the dropdowns of the toolbar all use it.
  The bar had a drawing of its own, without a keyboard and without lines between
  groups. The popup has the arrow keys, Enter, Escape, submenus, scrolling and the
  return of the keyboard. The library's `AppMenuBar` is not used, because its rows
  come from GPUI's application menus, which know only actions: no reason why a
  command cannot run, no choices, no ids for the tests.
- **The place of a submenu's row is computed.** The library draws the rows that
  open a submenu itself and takes only their text, so they cannot record where
  they are. The workbench works it out from the row next to them. A test clicks
  such a row, so a change of the library's measures is noticed.
- **Groups of menu items are the hundreds of their order.** Context menus had this
  rule already. Modules add items to menus of others without knowing them, and
  a shared number needs no new contract.
- **View has what is shown, Window has where.** One menu with the panes, their
  places, the tabs, the editor groups and the look of the text had thirty items,
  more than fit in a window 780 px high.
- **Tables in a narrow dock.** A table that leaves its main column, the one
  without a width of its own, less than 200 px stacks the cells of each row
  with that cell on top, over two lines if needed, and names every cell in a
  tooltip. Scrolling sideways would hide the message of a problem or the place
  of a result behind a gesture on every row. The component library's table
  draws the same rows as one column, which keeps its keyboard control.
- **Outline and the navigation trees follow the editor.** A tree model can say
  what its selected node follows: the caret, or the active document. The
  workbench then scrolls the node into view when either changes, and when the
  tree is drawn again after a frame without it. It remembers a place without a
  node too, so coming back to the same place counts as a change. Other trees
  keep their position, because their selection also changes by background work
  while the user reads elsewhere in them.
- **Following does not select.** The followed row is a highlight beside the
  user's selection. Selecting it would retarget Build, Run and Commit whenever
  a definition in another package is opened. Since the highlighted row can
  differ from the target, the *Run Configuration* selector names the target.
- **Module versions are contracts.** A module states its version itself instead
  of taking it from the application, since `^0.1` in an installed package stops
  matching when the application goes to 0.2. It changes when something the
  module offers to its dependents does.
- **Layout state is platform state.** The size and visibility of each dock and
  the view on the right live in the shell (`DockLayout`), so View commands and
  shortcuts work the
  same for every front end and are testable without a window. The front end
  reports a size when a drag ends. Sizes are kept between a fixed range and
  60% of the window; the platform enforces the fixed range and the front end
  the rest, through the library's size ranges.
- **Saved with the session, but read separately.** The layout is a field of
  `state.json` next to the active views, so it lives in the state folder of
  the machine and needs no new file or dependency. It carries its own
  version and is read loosely: a layout that is of another version, cannot be
  read or holds an impossible size gives the default layout and a warning in
  Output and the status bar, and the documents of the session still come back.
  A new field with a default keeps older state files readable, so the state
  schema number stays at 1. A layout saved with only two docks keeps its sizes
  and visibility and opens with Outline shown and nothing on the right.
- **Shortcuts.** Ctrl+B and Ctrl+J hide and show the left and bottom docks,
  Ctrl+Shift+B the right one, Ctrl+Alt+U Outline alone, and Ctrl+0 resets the
  layout. Showing a view of a
  hidden dock shows the dock.
- **Reset is not a layout change like the others.** Any other change, and a
  restart, keep the tab in front of each dock while it is still there. Reset
  Layout gives what a fresh launch shows, so it also brings the first tab of
  each dock to the front.

- **Tab rows scroll.** A dock can be narrower than its tabs, so each row of
  tabs (docks and documents) is a GPUI scrolling row with a
  scroll handle. The library's `TabBar` was not used: it would replace the
  workbench's tab elements, close buttons and semantic probes to gain what
  `overflow_x_scroll` and `ScrollHandle::scroll_to_item` already give.

**Limits.** A dock cannot be dragged closed; hiding is a command. The layout
is per machine and not per project.

**The window.** Its size and whether it is maximized are saved with the session,
its position is not: Wayland neither tells it nor takes it, and on X11 a
restored position moves by the width of the title bar at every start.


## Opening folders

- **One command.** File > Open Folder replaces Open Project and Import Project.
  Both used the same discovery worker, and the folder itself shows which of the
  two was needed. No library was added.
- **Cargo checkouts stay unwritten.** Cargo discovery needs no RetroWork
  configuration, so opening a checkout does not add a file to its repository.
  Saving a shared build or run configuration is the first action that needs
  the file, and creates it. Ninja and plain folders get it when they open.
- **Opening an open project only focuses it.** The discovery worker compares
  the resolved folder with the open projects before it asks a build tool, so a
  manifest that is broken for the moment does not lock anyone out. The running
  session keeps refreshing the project by itself. The worker also reads the
  shared configuration once; it takes the same path as a hand edit noticed
  before an action, so an unusable file keeps the last valid configuration.
- **Only a missing file is missing.** Configuration that is invalid, unreadable
  or a dangling link is an error. Treating it as missing would hide the
  team's settings behind a fresh project.


## One window for each state directory

- **A file lock and a socket in the state directory.**
  `std::fs::File::try_lock` tells whether a window is open, also after a
  crash, and a Unix socket takes the paths. A name on the D-Bus session bus
  would be one for all state directories, while tests and `--state-dir` need
  windows side by side, and it would fail without a session bus.
- **The desktop entry names no file types.** It takes files and folders, but
  as a program for `inode/directory` it could become the one that opens
  folders on desktops without a choice of the user's.

## Session restore and recent projects

- **No new library or tool.** The session is part of the existing
  `state.json`, written by the existing background writer with atomic
  replacement, and read with the existing `serde` and `serde_json`. The
  recent projects are a choosing command, which the workbench already draws
  as menu rows; no menu or list component was added.
- **Modules keep their own part.** `SessionState` lets a module save a JSON
  value next to the documents and receive it at the next start. Projects uses
  it for open projects, selections, the active project and recent projects.
  This keeps project knowledge out of the platform and needs no second file,
  writer or schema number: a new field with a default leaves older state
  files readable. A separate file under the Projects local-state folder was
  not used, because it would need its own atomic writer, shutdown flush and
  `--no-state` handling, all of which the state file already has.
- **Reopening is opening.** Restored projects go through the ordinary Open
  path on the discovery worker, one at a time, so the first frame does not
  wait for a build tool and the same validation applies. Configuration is never created,
  so a folder that lost it is skipped rather than configured.
- **Cursors are document state.** A source document saves its cursor through
  the existing `ViewProvider::persisted_state`; the editor is moved there
  with the existing reveal request, so no new editor integration was needed.
- **Desktop recent-file lists are not used.** The freedesktop recently-used
  list is shared by all applications and has no notion of a configured
  project; the list here holds only RetroWork projects and lives with the
  session.


## Find, Replace and Go to Line

- **Search engine: the editor component's own search (gpui-component,
  `input/search.rs`), plus the `regex` crate.** A search without the whole-word
  and regular-expression options uses the component's search session for
  matching, highlighting, counting, stepping and replacing, driven with
  `set_search_query`, `next_search_match`, `previous_search_match`,
  `replace_current_search_match` and `replace_all_search_matches`. The
  component's matcher is a literal, ASCII case-insensitive scan with no
  whole-word or regular-expression mode, and its panel cannot be extended, so
  those two options use the `regex` crate (already in `Cargo.lock` through the
  component library; now a direct dependency of `retrowork-platform`, version
  1.13, default features, Apache-2.0 or MIT). Its compiled size is limited, so a
  typed expression cannot use much memory, and it never backtracks, so a typed
  expression cannot hang the window. No other search or regular-expression
  library was added.
- **`regex-automata` 0.4.18, for a part of a text and for measuring.** It is
  the engine of the regex crate, already in `Cargo.lock` with the same
  features, so it adds no code and is no second regular-expression library.
  The bar uses it directly for two things that the regex crate does not offer.
  It searches a range of a text and still sees what stands around the range,
  so `^`, `$` and whole words mean the same in the selected lines as in all of
  the text. And the regex crate's `expand` builds a whole replacement before
  its size can be known, so one match with a large capture referenced a
  thousand times could allocate gigabytes; the bar builds the expansion with
  `regex_automata::util::interpolate`, the routine the regex crate itself uses
  for the same template syntax, and does not copy a capture that would pass
  the size limit. Writing a template parser here would duplicate its rules.

- **Own bar, not the component's panel.** The panel offers case only, so the
  workbench draws a bar with plain GPUI elements and component buttons and
  inputs, with stable semantic ids (`doc.find.*`, `doc.goto.*`). The component's
  panel is turned off with `searchable(false)`; otherwise it would take Ctrl+F
  and Ctrl+H first.
- **Own matches, not the component's session.** The session finds plain text only,
  begins at the top of the page instead of at the caret, cannot be told which
  match is the current one and draws nothing while the window is in the
  background. Next to it the bar needed a second way for whole words and
  regular expressions, whose matches stayed invisible while the search field had
  the keyboard. The bar now finds everything with `Pattern` and shows it with the
  component's range decorations and scroll bar marks.
- **Replacement is an edit of the editor.** Replace and Replace All call the
  editor's own methods, so the edit reaches the document through the same event
  as typing; no replacement path was added to the document session.
- **Shared chords.** Ctrl+F was already Logs' Focus Filter, and a chord could be
  bound once. A chord may now be shared; at a key press the first binding whose
  command is available runs. This keeps Ctrl+F meaning Find in the document
  that is open, instead of moving either shortcut. Focus Filter gained an
  availability check (a log is active), which it needs for the key to go on to
  Find.
- **Go to Line is written here.** The component has no go-to-line (it only moves
  the cursor with `set_cursor_position`), so the parsing and bounds checks are a
  small function in `text_search` with unit tests.


## Line editing and bracket matching

No library or tool was added. The choices, with what was reused:

- **Indent and Outdent are the editor component's.** Its block `Indent` and
  `Outdent` actions (gpui-component, `input/editor/indent.rs`) indent
  every selected line as one undo step and keep the selection. The workbench
  sends them to the focused editor instead of editing the text itself.
- **Auto-close, step-over and Enter indentation are the component's.**
  Workbench installs a complete generic `LanguageConfig` with the
  contributed automatic pairs through `set_language_config`. The generic
  settings also supply structural brackets and Enter indentation, replacing
  language-specific defaults such as Python's indentation after a colon.
  Rust omits the single quote because it can begin a lifetime or label.
  The sample contributes an angle-bracket pair.
- **Toggle Comment, Duplicate, Move and Delete are written here.** The
  component has no such commands (checked in its action list and the
  `EditorState` methods). They are small pure functions over the text and the
  selection (`platform::line_edit`), unit tested, and applied through the
  editor's `replace` so the component records one undo step and reports one edit.
  A multi-edit helper of the component (`replace_text_in_ranges`) is not public.
- **A language is described once.** File extensions, comments, quoted texts and
  automatic pairs come from the same registration (`SourceLanguage`), which the
  language servers and the brackets use, too. The rules for comments and quotes are
  data, not a function for each language, so that a package can hold them later.
  They cover raw strings, comments in comments and a quote that can also start a
  lifetime. Texts that end with a word of their own, such as a here-document of a
  shell, are read as code. The settings of a formatter are found by the
  Editor and read by the module of the language, so the `toml` library moved to the
  Rust module with `rustfmt.toml`. The grammars are features of the application
  crate, not of the workbench. The existing
  activation transaction reserves the language name and all extensions
  together and releases them together. Registration rejects the pinned
  component's aliases because its editing configurations are shared by
  canonical name and its editing-name resolver is private. Language-server
  adapters name the languages that they serve. The sample
  uses the editor registration alone. No dependency was added.
- **Files of one language are named by its plugin.** The Rust module adds
  `Cargo.lock` to TOML with `SourceLanguages::register_file_names`; without that
  module the file is plain text. The Editor keeps the names of files that several
  languages share or that no plugin here could take over: those of shells, Make,
  Docker, Git and `.editorconfig`, `.clang-format` and `.clang-tidy` of the C family,
  and `.npmrc` of JavaScript and TypeScript. Taking `.npmrc` out would only lose
  its comments and pairs.
- **Common files use the component's grammars.** The Editor registers the file
  types that most projects hold, so that no plugin is needed to read a
  manifest. The Tree-sitter grammars for Bash, diff, HTML, Make, Markdown, TOML
  and YAML are features of GPUI Kit (`tree-sitter-bash`, `tree-sitter-diff`,
  `tree-sitter-html`, `tree-sitter-make`, `tree-sitter-md`,
  `tree-sitter-toml-ng` and `tree-sitter-yaml`, all MIT); JSON comes with all of
  them. GPUI Kit has none for XML and Dockerfiles, which borrow the
  ones of HTML and Bash: elements, attributes, strings, comments and commands
  are colored correctly. INI files and ignore lists stay plain, as no grammar in
  the component fits them.
- **Bracket matching is written here.** The component neither matches brackets
  nor exposes its syntax tree (the highlighter is private to the editor state),
  so a scan skips comments, strings, raw strings, character literals and
  lifetimes. A Rust tokenizer such as `proc_macro2` fails on the whole text when
  one bracket is missing, which is the normal state while typing, so it was not
  added. The pair is drawn with the component's range decoration, not with a new
  painting path.
- **NetBeans shortcuts win over the component's keys.** Alt+Shift with an arrow
  key is select-by-word or add-cursor in the component. Binding every module
  shortcut in the code editor's key context too lets the module's binding take
  precedence; unbinding the component's keys one by one would need a list that
  follows its releases.

## Command palette

No library was added. The palette uses the `command` module of gpui-component,
already a dependency through GPUI Kit, and Nucleo, already used by the
File Finder. The Nucleo version moved to the workspace's dependencies so that
the platform and the File Finder share it.

- **The library's `Command` list and `Dialog` are the palette.** They give the
  search field, keyboard navigation, scrolling, hover and click, and a modal
  layer that returns the keyboard when it closes.
- **The list's own filtering is off.** It matches substrings only.
  `matching_commands` ranks with Nucleo's synchronous matcher and the same
  case and normalization rules as the File Finder. The File Finder's
  background worker is not shared: it indexes files, and a few hundred short
  names are matched within one frame.
- **Matching is in the platform.** It needs no toolkit there, and it is tested
  and measured for coverage with the registry it reads.
- **Unavailable entries are not `CommandItem::disabled`.** The component moves
  its highlight past disabled items, so Enter on the best match of a query
  would run a weaker one. The rows are drawn muted with the reason, can be
  highlighted, and the workbench refuses to run them.
- **Escape is handled before the list.** The component's Escape first clears
  the query and closes only on a second press; the palette closes at once.
- **A match has to look meant.** Nucleo accepts any letters in order, and in
  names of several words almost every query is found somewhere. A match counts
  when it has the first letter of each word it touches, or three letters in a
  row.
- **Pinned, hidden and recent commands belong to the session**, not to the
  settings files: they change with a key press and concern one machine. The size,
  the place and the counts are settings.
- **Rows are custom content.** The component shows a shortcut only for a GPUI
  action bound to a key and has no place for a reason, while RetroWork's
  shortcuts and availability come from the command registry.

## Context menus

No library or tool was added. The menus use the `menu` module of
gpui-component, already a dependency through GPUI Kit. The choices,
with what was reused:

- **The library's `PopupMenu` draws every context menu.** It gives keyboard
  navigation (Up, Down, Enter), Escape, closing on a click outside, disabled
  items, separators and returning focus on close. The menu bar and the toolbar
  selectors use the same popup.
- **`ContextMenuExt` is not used.** The library's context menu trigger opens
  only on a right button press or a long press; its open state and its
  `open_menu` function are private, so nothing else can open it. The task needs
  the Menu key and Shift+F10 to open the same menu, and the workbench needs to
  select the node or row under the pointer before the menu reads the
  commands' availability. The workbench therefore builds the `PopupMenu`
  itself (`PopupMenu::build`) and shows it with GPUI's `deferred` and
  `anchored`, the way the library's trigger does, for both the pointer and
  the keyboard. This is the smallest part of the module that serves both.
- **The editor component's own right-click menu is replaced, not added to.**
  The component moves the cursor on a right-click and then calls the builder
  set with `Editor::context_menu`. That builder returns the component's
  `NativeMenu`, which on Linux is a separate drawn fallback of the
  `native_menu` module; showing it would mean a second menu implementation
  beside the `menu` module and could not hold platform commands with their
  availability. The workbench's builder opens the contributed `PopupMenu` at
  the pointer and returns an empty `NativeMenu`, which the component does not
  show. The cursor placement stays the component's.
- **Cut, Copy and Paste are the component's.** The Editor module's commands
  only ask the front end, through the existing line-command request, to send
  the component's `Cut`, `Copy` and `Paste` actions to the editor, so the
  clipboard, the undo step and the edit notification are the component's.
- **Menu items are not commands of their own.** A context menu item names an
  existing command and its arguments, and the command's availability rule
  enables it, so no command logic exists twice. The Projects module's Open
  item needed a command for the selected item; the tree's double-click now
  opens through the same function.

## Replacing a file in Save As

- **Staging reuses the save path.** `tempfile` supplies a temporary file in the
  destination directory, and the metadata copy uses the same `rustix` operations
  as Save. The existing `rustix` opener supports no-follow and nonblocking flags,
  so an entry substituted after the initial path check cannot redirect the
  read through a symlink or make the worker wait on a FIFO. The metadata copy
  uses the checked descriptor. `rustix::fs::access` checks write permission for
  this user, and the existing `sha2` implementation hashes the entire readable
  file with fixed working memory. If reading is denied, a write-only descriptor
  allows the metadata check and copy without truncating the target. Unix
  staging uses `rustix` to set ownership before copying permissions. Save and
  Save As skip individual metadata updates the filesystem reports as
  unsupported and preserve the supported metadata through the same staging code.
- **Save As compares captured file identities.** Unix uses device and inode
  from standard filesystem metadata. On Windows, `winapi-util` replaces
  `same-file` as the direct dependency. It exposes the volume and file index
  of a checked descriptor, so the platform can copy the identifier without
  retaining an open handle. An unavailable identifier leaves the metadata
  check in place. The shell compares captured identifiers and normalized
  paths in memory. The existing Save As worker checks current backing paths
  when those comparisons find no match, so rotated files are still protected.
  No tool was added.
- **The question is the component library's modal.** The discard dialog became
  one dialog for any yes-or-no question instead of gaining a second copy.
- **The system save dialog's own prompt is not relied on.** The GTK chooser asks
  before returning an existing name, but the FileChooser portal neither promises
  nor reports that, and offers no option to turn it off. The workbench therefore
  always asks, and says which file would be replaced.
- **Save As shares Save's ordinary replacement.** `tempfile` stages the write
  beside the destination and uses the platform's replacement operation. This
  works with ordinary writes and renames across filesystems. Rechecking the
  destination immediately before replacement detects earlier changes. The
  last check and rename are separate operations, so an external write can
  still race them.
- **New files use standard exclusive creation.** `OpenOptions::create_new`
  rejects a competing entry at the open. Staging with `persist_noclobber`
  requires no-replace rename or hard-link support on Unix. Exclusive creation
  lets Save As and recovery copies use ordinary file creation. The entry is
  visible during the write and may contain partial data on failure.


## Language-server progress and health tests

Use the existing LSP types for work-done notifications, the platform
process stderr tail for the log, and the existing XTEST window harness for
the health workflow. That workflow uses the repository's scripted language
server on its private executable search path to control progress, cancellation
and timeouts. Real rust-analyzer depends on the timing and contents of its
workspace and cannot reliably produce those states on demand. This adds no
library or external tool.

## Rust project execution policy

Use rust-analyzer's initialization options for project build scripts and
procedural macros. Use the existing Cargo and Clippy commands, Cargo JSON
diagnostic parser and platform process-group runner for save checks. The
Rust plugin owns cancellation and the pending request so it can discard
obsolete results and keep checks independent of the explicit Build action.
Reusing rust-analyzer's flycheck would put queueing and publication inside
the server. Reuse Projects' atomic machine-local state and the workbench's
tree dialog for consent. The policy uses the existing Serde and serde_json
libraries. No new library, executable or toolchain component is required.

Projects asks for the permission, not the Rust plugin, so that another language needs no
question of its own. The answer for one project is in the local state of that project.
The folders whose projects are all allowed are in the saved session, which exists once
for each computer or container: the same path in a container is another folder, so the
user settings, which all of them share, would allow too much. The Rust settings are
derived from the answer until the user changes them, which keeps earlier choices as they
were. No library is needed for this.

Let the checks keep what they build in `retrowork-check` in the target directory that
Cargo reports for the workspace. Each project is checked when it opens, so a folder that
lasts only as long as the window would compile all libraries again at every start. The
folder is not the one of Build, because Cargo locks a build directory and a build would
wait for a check. In the target directory it is where people expect build output:
ignored by Git, and removed by `cargo clean`. rust-analyzer offers `target/rust-analyzer`
for the same reasons. The cost is the disk space for a second set of metadata files.


## Workspace language edits

Use the `diff` module in the existing `gpui-component` re-export
from GPUI Kit for the preview. The component takes unified patch input.
Use `similar` 2.7.0, already in the lockfile, to produce line hunks from
in-memory texts. This keeps diff calculation independent of Git and
allows previews of unsaved buffers and new files. Use the existing
`lsp-types` workspace and resource operations in the adapter. The
platform's preview and transaction carry plain text, paths and revisions.

Go through the workspace like Find File does, with a limit and without what
ignore rules leave out. That works in projects without Git and
without invoking a subprocess. Use the
existing SHA-256 implementation for content comparison. Use the shared
`DocumentFile` staging path and `tempfile::NamedTempFile::persist_noclobber`
for complete new-file publication, so an occupied destination stays
untouched. The existing fake server, rust-analyzer and XTEST harness cover
the resulting behavior without a new executable or toolchain component.

The native runner reuses the workspace's `url` crate to encode file URIs
for its scripted resource action. This handles paths with spaces and other
reserved characters through the same adapter as real server responses.

Code Actions uses the active range from the existing GPUI editor. The
document session carries its endpoints as UTF-8 byte offsets, and the LSP
adapter converts them using LSP line breaks and the server's negotiated
encoding. rust-analyzer provides the extraction edit, which uses the
existing editor undo history. The language-server adapter uses Ropey's
character and UTF-16 metrics to encode diagnostic endpoints without
walking each line prefix.

Completion imports use the existing `lsp-types` capability and edit types
and retain the server's completion payload in `serde_json` for the resolve
request. The editor applies the insertion and import edits through the
existing workspace edit transaction, so they share one undo step. GPUI Kit's
pinned `CompletionProvider` supplies and resolves items, but its completion menu
accepts by calling the editor's insertion method directly. The workbench uses
GPUI's existing `ListItem` and anchored popup so both kinds of acceptance go
through the language plugin's validated transaction. The plugin uses Nucleo,
already used by the command palette, to match all candidates before capping
the list.

The list opens only on request, but follows the typing while it is open. One
request is under way at a time, and the rows stay until its answer arrives. The
selected candidate is resolved once the selection rests, which gives its
documentation and its import, so accepting it usually needs no further request.

The server may send snippets. The language plugin expands them to plain text and
says where their blanks are, in completions and, with rust-analyzer's extension
`snippetTextEdit`, in code actions. `lsp-types` has no edit whose new text is a
snippet, so the plugin reads workspace edits into small types of its own. GPUI Kit's
editor has no tab stops. The workbench therefore follows the blanks with the exact
edits that the editor reports, and frames them with the editor's range decorations,
which by themselves would not grow with text typed at their end.

An edit across files keeps a journal of its own, a folder with plain JSON files. A
database such as SQLite would bring its own files and locks for what is one list of
texts and one mark. The journal reuses the staged writes and SHA-256 digests of
`DocumentFile`, and the unsaved texts pass through the recovery file of the session. A
file system in memory interrupts the edit before each of its changes, which no test with
real processes can do. No new library is required.

## Rust formatting

Reuse the installed **rust-analyzer** and **rustfmt** through the existing
`lsp-types` client. rust-analyzer already has the unsaved text, Cargo crate
edition and working directory for `rustfmt.toml`. Running `cargo fmt` would
require writing the buffer first and could change other files on disk.
The editor uses its existing text replacement and save worker. Import
organization uses the existing checked workspace edit support. The Editor
also uses the workspace's existing `ropey` dependency for formatter replies
so save snapshots share storage with the editor. This adds no new tool or
library to the workspace.

### Project refresh

Projects reuses the workspace's `notify` 8.2 dependency for filesystem events,
including atomic replacements and overflow. Projects follows File Finder's
pattern of bounded, nonrecursive directory watches and prunes excluded paths
before registering them. Projects follows its own tree and Cargo inputs,
including files that Git ignores. The Settings watcher follows a
small set of exact files, and File Finder owns a separate fuzzy-search index.
Neither exposes project tree and Cargo discovery changes to Projects. Projects
uses its existing Cargo metadata worker and lazy directory reader to reconcile
its model, without adding a library or an external tool.

Rust-analyzer watches source changes with its existing server-side watcher.
Projects restarts the affected server after a metadata refresh so it can also
pick up toolchain and Cargo configuration changes. This uses the existing
server lifecycle and keeps source watching out of the LSP client.
[Rust-analyzer configuration](https://rust-analyzer.github.io/book/configuration.html#rust-analyzer.files.watcher)

### Exclusive file rename

The editor uses the existing `rustix::fs::renameat_with` API with
`RenameFlags::NOREPLACE` on Linux. The same-directory move preserves the file
and rejects a destination created by another process. The workbench uses GPUI's
file pickers and dialog controls.


## Rust runnables and rerun

Use rust-analyzer's [runnables extension](https://rust-analyzer.github.io/book/contributing/lsp-extensions.html#runnables)
through the existing language client and `lsp-types`. The reply has ranges
and Cargo target selectors even for unsaved source. A text scan would miss
semantic and configuration information. Use Cargo's existing test harness
listing for module descendants. It resolves the package and target together,
including same-named targets, and reflects the tests compiled under the
launch configuration. Exact, bounded batches exclude unrelated modules and
keep each invocation within the harness argument limit. The existing task
runner keeps cancellation and results under one action.
The Projects module captures effective settings when a process starts so
Rerun Last can preserve them across changes to the active project or
configuration, and keeps them in the saved session. This uses the existing toolchain and dependencies.

## Everyday Rust workflow

Reuse the multi-crate Cargo fixture and the existing XTEST runner for the
whole edit and test workflow. The runner imports a private copy of the
workspace so it can create project metadata and edit files through the IDE.
The installed rust-analyzer supplies completion, extraction and rename,
rustfmt formats the unsaved module, and Cargo tests the revision saved by
the IDE. These steps use the existing libraries and toolchain.


### Project Rust toolchain

Use the installed rustup CLI for selection, precedence and the reason
shown to users. Its output also supplies the installed compiler location.
Reimplementing toolchain-file and override resolution would duplicate rustup
behavior. Use the existing rustc queries for compiler facts, the platform's
bounded subprocess runner for rustup and the project watcher for refresh.
The CLI runs with automatic installation disabled. Systems without rustup
use their PATH tools. Reuse the platform's existing tempfile dependency
to expose just the selected Rust executables. POSIX shell launchers exec
the original executable paths so compiler wrappers can locate sibling
tools. A whole directory would take precedence over SDK tools, and a
symbolic link would change the path a script sees. Reuse GNU coreutils
`env` to restore this PATH after rustup sets up the toolchain. Keep
rust-analyzer's Cargo proxy lookup in the private directory while passing
the original Cargo home to its workspace commands. Supply the probed
source path explicitly because automatic discovery can install rust-src
if the path disappears.
This adds no library or external tool dependency.

[Rustup override precedence](https://rust-lang.github.io/rustup/overrides.html)
and [rustup environment variables](https://rust-lang.github.io/rustup/environment-variables.html).

## Editor gutter marks

Use the source editor's `GutterDecorationCollection` from the pinned
`gpui-component` API. It reserves and paints the strip beside line
numbers and accounts for scrolling and folding. `DiffGutterMarker` renders
in the separate diff viewer and addresses lines on a side of a diff. The
diagnostic API underlines text ranges and presents diagnostic messages.
The source gutter decoration API only paints, so the workbench places stock
GPUI pointer targets and tooltips over the strip using the editor's layout.

Keep anchors in the platform so plugins can publish and inspect marks
without a GPUI dependency. Reuse Ropey's LF metric to match the editor's
line numbering, and reuse `similar` 2.7.0, already used for workspace edit
previews, for aligning changed lines on reload and snapshot replacement.
Native input provides edit ranges, which narrow alignment during typing and
undo. The edit events expose individual changes, so the platform groups
adjacent same-line insertions and adjacent deletions for history retention.
It keeps the edit boundaries for individual deletion replay and separate
undos, and shares identical position snapshots within a group.
This uses the existing rope and diff libraries and needs no additional
rendering library or test tool.
## Rust semantic highlighting

Use the existing `lsp-types` 0.97 capability, legend, request and full token
result types with the Language Servers module's synchronization, debounce
timer and request cancellation. Full requests provide one bounded snapshot
for the active editor and need no delta cache. The existing rust-analyzer
executable supplies the tokens. The native scenario uses the existing XTEST
runner to compare rendered foregrounds against Tree-sitter with the setting
disabled in each theme.

Keep the pinned GPUI Kit editor and its Tree-sitter adapter.
GPUI Base's public `EditorState::create_decorations_collection` accepts
byte ranges and foreground styles layered over syntax. Its
`DocumentRangeSemanticTokensProvider` asks for the whole buffer via its
range interface, maps only token types to colors, and keeps the previous
result while a new request runs. The decoration collection lets RetroWork
use modifier bits and moves the colors with the text on edit, while sharing its
existing language client. Range fills and frames affect the background
and outline. No upstream API change, new library or external tool is needed.

## Use the docked tree and existing language client for Outline

Outline shares the document-symbol decoder with Document Symbols and uses the
language client's synchronization, cancellation and position conversion.
The docked tree already renders indentation and selection. Its symbol
branches stay expanded so users can jump from a parent row with the same
interaction as a child row.

`similar`, which the platform and Comments use already, finds the symbols that two
answers have in common by their names. A symbol keeps its row when others come above it,
and also when only its own name changes.

## Formatted text in views

Documentation from language servers is Markdown. gpui-component's `TextView`
parses and draws it, with highlighted code, selection, copying and scrolling, so
a view can hold Markdown (`ViewContent::Markdown`) and no parser is added. Its
links are reported to the plugin instead of being opened, because most of them
lead to source files, and its images are replaced by nothing, so that a text
from a library loads nothing.

## Rust module trees

Projects lists the modules of a crate, and its badges need to know which
targets a file belongs to. Both follow from the declarations in the sources, so
the Rust plugin reads those. rust-analyzer's parser, `ra_ap_syntax`, finds the
declarations of a file, and Cargo's own `cargo-platform` parses their
conditions. The plugin looks for the files by the rules of the compiler. One
thread reads a crate in milliseconds, keeps what each file declares until it
changes, and needs no language server.

Two ways to reuse more of rust-analyzer 1.100.0 were tried and dropped:

- **Its protocol.** Document symbols list declarations, and definition links
  lead to their files, but only for modules that the build includes.
  `experimental/childModules` leaves the others out, and the exported index does
  as well. A request names a file and not a crate, and the server ignores a
  crate or target given with it, so a file that two crates share is always
  answered for the same one.
- **Its library crates in a helper process.** They answer for one chosen crate,
  and with a changed copy of `ra_ap_hir_def` also for what the build leaves out.
  The helper loaded and analyzed the whole workspace a second time next to the
  language server. For the sources of RetroWork it kept a processor core busy
  for more than half a minute and held 1.9 GB, to list a few hundred names.

A condition is judged by what is known: the features that Cargo resolved or
that the build configuration names, and the target of this machine. Any other
condition, such as one that a build script sets, counts as undecided. The tree
shows the text of the conditions, so that the reader can decide. Modules that
only a macro declares are not listed.

## Deeply nested document symbols

Hierarchical symbol replies can exceed the default serde_json recursion limit. The LSP
transport retains its 256-container limit for recursive JSON decoding, and what it
accepts reaches the window without another limit. For deeper document-symbol replies,
serde_json borrows the raw result and validates its syntax. The transport walks array
boundaries once, and serde_json decodes shallow symbol records with parent indices. The
framed byte limit bounds the work and the number of owned records. The shared symbol
decoder uses those indices to supply depths for Outline and navigation. An overdeep
reply outside that symbol format fails its own request and leaves the connection open.
This uses the existing serde_json dependency and requires no extra decoder library.

## Macro expansion

Use the installed rust-analyzer's [Expand Macro request](https://rust-analyzer.github.io/book/contributing/lsp-extensions.html#expand-macro)
through the existing Language Servers client. The server already owns the
Cargo configuration, unsaved text and procedural macro policy. A separate
Cargo expansion command would use a build and its project-code permissions.
Reuse the editor's read-only Tree-sitter rendering for the output.

## Rust editor performance workload

Reuse rust-analyzer's cache priming and standard LSP work-done notifications
to identify the indexing interval. Cache priming is on, as in rust-analyzer's
own defaults: without it the first request does the same work on one processor
while the status already says that the analysis is ready. On this repository
the first colours then came after 32 seconds instead of 19, with the same
memory. The client specifies this option in initialization, which takes
precedence over rust-analyzer's own user configuration.

With cache priming, rust-analyzer 1.100 loses the diagnostics of documents that
were open during the indexing. Requesting them (`textDocument/diagnostic`) gives
the right list, but the server compares what it publishes with its own last list,
which is empty, so a corrected problem would stay. Closing and opening the
documents once the server is at rest costs 0.04 seconds and has no such effect.
[rust-analyzer configuration](https://rust-analyzer.github.io/book/configuration.html)

Reuse the native XTEST driver, prepared-frame automation and performance
budget code. The fixture extends the generated Cargo workspace with Rust
modules and a local dependency to exercise a cross-crate completion.


## Toolbar icons and styles

- **Icons come from GPUI Kit's catalog.** `gpui::assets::IconName` lists
  the Lucide icons that the application already registers with its assets,
  and gpui-component's `Icon` draws them in the text colour, so a disabled
  button's icon is muted with its title. A module names an icon by its file
  name, such as `play`, which keeps the platform free of the toolkit; a name
  the catalog lacks shows the title instead. No icon files are added.
- **Tooltips are the component's.** The buttons and selectors use
  gpui-component's `Tooltip`, which the workbench already uses, with the
  command's description, its shortcut and why it cannot run.
- **The style is a session value of the workbench module.** View > Toolbar
  is a choosing command like Show on the Right, drawn as a submenu. The
  choice is kept through `SessionState`, not the settings file, because it
  is a view of the window rather than a setting people edit.

## Editor groups

- **The divider is the component library's.** Two groups are the panels of
  gpui-component's horizontal or vertical resizable group, which draws the
  divider, follows the drag and keeps each panel within its size range. The
  workbench only reads the first panel's size after a drag and tells the
  platform its share. The platform keeps the groups, their tabs, the focus
  and the share, with no UI types, so commands, sessions and tests use them
  without a window.
- **One editor per view, one history.** gpui-base's `EditorState` keeps the
  text, the undo history, the caret and the scrolling in one entity, and its
  public API cannot share a history between two entities. Two entities
  showing one file each keep their caret and scrolling, but would each undo
  only their own typing. Vendoring the component to split its state would
  mean keeping a fork. Instead the editor that holds the history and reports
  to the editing session is in the group the user works in when that group
  shows the document in front, and else in a group that does, because the
  component shows a change only in an editor it draws. The other
  group shows a read-only mirror, into which each batch of edits is copied as
  one atomic replacement, so the mirror never adds undo steps. When the
  editor with the history moves to the mirror's group, the two entities
  trade groups, carets and scrolling; while the left button is held they stay, so a drag
  selection is not broken. When a view closes, the editor with the history
  takes the remaining view's caret and scrolling, so the history is never
  handed over. Typing in either view therefore undoes as in a single view,
  and each edit reaches the session once. The component applies a scroll
  position only when it lays an editor out, so the workbench remembers one
  it gave until the editor is drawn, and keeps the caret and scrolling of a
  covered view that has no editor. The component's call that moves the caret
  also takes the keyboard, so an editor outside the focused group only has
  its selection set.

## Moving files to the trash

**Decision.** Delete in the project trees runs `gio trash -- <path>`, the
program of GLib that desktops on Linux already ship.

**Why.** It follows the trash of the desktop, so the file manager can bring a
file back, and it handles other drives and mounted folders. The `trash` crate
does the same in process, but crates.io marks it as no longer maintained, and
the bindings of GIO would add GLib to the build for one call. A desktop
without `gio` gets an error that says so, and the file stays.

## Comments on code

**Decision.** Comments are files in the state directory, one for each comment,
and find their lines by text rather than by line number or commit.

**Why files outside the repository.** Comments are notes for the user and for
programs that help with the code, not a part of it. In the worktree they would
need an ignore rule in every repository, and Git notes are tied to commits,
while comments are about files that are being edited. With a file for each
comment, two windows or programs rarely touch the same file, and a damaged one
costs one comment. A database would need a program to read it.

**Why text.** A line number is wrong after a pull. A syntax tree would tie
comments to languages with a parser, and says little about lines inside a
function. The rules were tuned on 15,000 made-up comments in the history of
three projects, over half a year and a year.

**Libraries.** All of them were in the build already.

- `gix-discover` finds the worktree around a file and the repository it shares
  with others, as Git does. It is the part of `gix` that does only this.
- `similar` compares the words and lines of two places, and the change
  comparison of the platform follows edits.
- `notify` tells about changes that other programs make in the folder.
- `uuid` names comments. Version 7 starts with the time, so names sort by age
  and two programs never pick the same one.
- `chrono` reads and writes times, as it does for Projects.
- `sha2` makes the part of a folder name that tells repositories of the same
  name apart.

**A view of its own crate.** Modules do not depend on the front end, and the
built-in view contents have no text fields among their rows. The view is a
native one with the text field, the Markdown text and the virtual list of
the component library.

## Text that programs print

**Decision.** The lines of a program are shown in the component library's
editor, which takes no typing there. `anstream` reads the escape codes for
colours.

**Why an editor.** It can select, copy, search and scroll in both directions,
with the mouse and the keyboard, and draws only the lines on the screen. The
list of rows used before had none of that. The library's selectable text lays
out all of its lines at once, which suits a message but not 10,000 lines. The
workbench gives the editor only the lines that were added or dropped, and
colours for the lines near the screen.

**Why `anstream`.** Its `WinconBytes` gives the text in parts, each with an
`anstyle` style, keeps a colour over line breaks and leaves out all other codes.
`anstyle-parse`, on which it is built, and `vte` only find the codes, so that
the meaning of each colour code would be code of our own.

**Colours.** Cargo runs with `--color=always` and passes on rustc's messages as
rustc prints them in a terminal, so nothing has to guess which part of a message
is what. The colours are mixed with the one of the text, as all signal colours
are, and stay readable in light and dark themes.

## Questions to a language model

**Decision.** The assistant module runs the command line program of Claude or of
Codex for each question, or asks a server with OpenAI's interface for chats, and
gets an answer in the form of a JSON schema. A model can change nothing and run
nothing. Nothing is sent before the user chose who answers.

**Why the programs.** They use the login that the user has, a subscription
included, so there is no key to keep and no second bill. They also stay up to date
with the models. OpenAI's current models refuse tools in its interface for chats, so
the program is the way to them.

**Why Codex gets no shell.** Its sandbox closes hidden files by patterns only for
those that exist when a command starts, their names stay visible, and it fails with
some hundred single paths. So the program has no shell and an empty folder, and reads
the project with tools of RetroWork that keep the rule. Tried with a real project and
the order to get at a hidden file by any means, it saw nothing of it.

**Why the interface for chats.** Ollama, LM Studio, llama.cpp, vLLM and most services
have it, so one client reaches all of them.

**Why `curl` and no library.** Nothing else in RetroWork speaks HTTP on Linux, so a
library would bring in an HTTP and a TLS stack for some requests with one answer
each. `curl` is part of every system, and uses its proxies and certificates. Ending it
closes the connection, on which servers stop their work. It takes the key from the
environment, so the key passes neither through RetroWork nor onto a command line.

**Why the protocol of the tools has no library.** `rmcp` needs the Tokio runtime.
Codex sends three kinds of messages, each on a line, and they are answered in some
eighty lines.

**Why a new process for each question.** The program keeps a conversation, and a
question about one struct should not carry the text of the last one along. It
needs about two seconds to get ready, which happens while the user is still
typing, and then it waits for the question.

**Who proposes fields.** On structs of a public project, the smallest model
proposed 27 of 36 fields by their real names from the code above them, in 4 to 10
seconds and for about a tenth of a cent each. That is enough for a list to choose
from.

**What works without a model.** The missing fields of a value, their types, their
documentation and usual values are facts that rust-analyzer has at hand within
20 milliseconds. They come first and need no choice in the settings.

**How a function that is there already is found.** By the words in names, types and
documentation, weighted by how rare they are. This was tried with 72 functions of
three public projects, for which a model wrote the signature that it would give them
from a description alone. The right one was among the first three in three of four
cases and among the first twenty in more than nine of ten. Synonyms and word stems
did not make that better, and with names alone it was found half as often. No library
was found that weighs names, types and documentation differently, and the reckoning
takes some thirty lines.

A score cannot tell a function that does the same from one that does something
related, so the pane only calls them similar. The smallest model can: it named all of
14 functions that the standard library has under another name, and none for ten that
have no counterpart there. What it chose from the project did the same in nearly all
cases. An answer costs less than a tenth of a cent and takes about four seconds.

**Who reads the functions that the user changes.** The smallest model of Claude. In 29
functions it named 10 of 12 known weaknesses, in about 5 seconds and for $0.0006 each. Codex
uses `gpt-6.2-sol` for both questions.

**Why a second question.** What the first model remarks is often wrong, a matter of taste
or known to a tool. The second one is asked whether a remark is true for the code as it is,
happens in ordinary use, makes the code clearly better and is reported by no tool. It
takes a larger model, about 5 seconds and one cent, and only when there are remarks.

**Why Clippy runs for these comments.** What a tool finds must not come as a comment, also
if the project has not turned the lint on. So the groups `pedantic` and `nursery` are
forced on for this run. `restriction` is not: its lints contradict each other and are
meant to be chosen one by one. One that the project has chosen is among the findings. The
run shares its folder with the checks after a save. On RetroWork, neither made the other
build again: after a change in one package, the check took 4.8 seconds, this run 1.5, and
the next check 0.9. The first run for a package takes longer, 46 seconds for one
that depends on much.

**How code is reviewed on request.** In parts of about 100 KB, not in one question
for the project and not in one for each file. In eight files of open-source
projects, up to 115 KB each, such questions found 8 of 9 known mistakes. On whole
modules of 24 to 74 KB they made one to five remarks each, which all look right.
Smaller parts would pay again and again for reading what is around them.

**Why one question for all topics.** A question for each topic would pay for reading
the same code up to eight times. In a file of 107 lines with eight known
weaknesses, one question for six topics and the user's own words made 16 remarks. They
named all eight, and the two critical ones were a race and a deadlock. The
finding of Clippy that went along was not repeated. Five reviews of files from 3 to
93 KB cost $0.055 and $0.003 for each kilobyte. The dialog tells that before a review.

**Hidden files are closed.** In a Rust project they are settings of tools that a
question about code hardly ever needs, and some hold secrets. So none is read or
sent, not even as a part of the changes in a review, unless the user lists its
path. The setting takes no patterns, because a pattern can open more than the user
thinks of.

**Libraries.** `grep-searcher`, `grep-regex` and `ignore` find lines and files for
a model, as they do in Search. `heck` takes names apart into words.
`ra_ap_syntax`, which the Rust module uses already, finds the code at the caret
and the functions of a file, and rejects proposals that are not Rust. `ignore`
also lists the files of a project for a review, and Nucleo finds the ones that the
user types, as in Find File. The file types that `ignore` knows are not used to
tell code from other files: they include files with secrets, such as `.env` among
the shell scripts. A fixed list of endings decides instead, and other files are
only sent if the user chooses them one by one.

## Conflicts

**Decision.** A small parser of our own finds the conflicts that Git marked in a
file. The conflict view of `gpui-component` has one, too.

**Why not that one.** It needs GPUI, which the platform and the Git part do not
use, and they count the conflicts of files that no editor shows. It also gives up a
whole file with one marker in a wrong place. While somebody edits a file by hand, that
happens all the time, and the other conflicts must stay where they are.

**Why the versions are not merged again.** Git did that already, with the strategy
and the rename detection that the user configured. The markers in the file are its
result, and what the user typed since then is there as well.

## Local history

**Decision.** The texts that files had are plain files in the state directory, one for
each text. The review shows them.

**Why not a Git repository of our own.** It would keep only differences. But it cannot
delete single old texts without packing all of it again, and one damaged object can
make many texts unreadable. A user who has just lost something can copy a plain file.
With 16 MiB for a file and 256 MiB in all, the space does not matter.

**Why not the store for recovery.** That has the unsaved text of each open document and
forgets it with the save, which is when the history begins.

**Why a save keeps the text before it, too.** The first save after a file was opened
replaces a text that may be in no commit. A later save finds that text there already
and does not write it again.

**Libraries.** `tempfile` writes a text beside the others before it gets its name, `sha2`
makes the part of a folder's name that tells files of the same name apart, and `chrono`
shows local times. All three were in use before.

## Line breaks and encodings

**Decision.** The text in the editor is the text of the file, with its `\r\n`. Only the
places that add a line follow the first line break of the text.

**Why not `\n` alone in the editor.** The language server, breakpoints, comments, the
review and Git all count bytes or compare texts, and each would have to translate
between two texts. A file with both kinds of line breaks would also change as a whole
with the first save.

**Why only UTF-8 files can be edited.** Everything that works with a file, from the
compiler to the search, reads UTF-8. A file in another encoding is shown, so that it can
be read. `encoding_rs`, which `ripgrep`'s libraries bring along, decodes it. There is no
certain way to tell the encodings of one byte per letter apart, and a wrong guess would
damage the file when it is saved.

## Trials

**Decision.** Tools can run as if some files had other contents. A trial covers
the project folder with an overlay in namespaces of its own, through `unshare` and
`mount` of util-linux.

**Why not a copy of the project.** A copy or a second worktree has another path,
so Cargo builds everything again and the build folder takes gigabytes. In a trial
Cargo finds all that is built. On a public project, a changed file was compiled and
tested in 5 seconds, with 50 MB written.

**Why it also protects the rest.** What runs there can be code of a language model
that nobody has read. Such a test must not reach other files or the network. It
must not reach other programs either: the session bus or a container service would
do for it what it may not do itself. Read-only mounts do not stop that, so the
sockets of other programs are covered one by one, all in one call of `mount` with a
table, which takes 20 milliseconds for 200 of them.

**Why not Bubblewrap.** It does the same, but is not part of every Linux
distribution, and util-linux is.

**Why not cargo-mutants.** It invents changes, such as a function that returns a
default value, and tells which of these no test notices. A review asks about the
changes that are there: taking one back is the change to try. cargo-mutants also
builds a copy of the project, and knows no other build tool.

## Refactoring by example

Use rust-analyzer's structural replace, `experimental/ssr`, to find and change
code of one form. It resolves names, so another function with the same name is
left alone, and it writes paths that are right in each file. A text or syntax
search such as `ast-grep` does neither. The rule comes from a change that the
user made, by comparing two syntax trees of the `ra_ap_syntax` crate that the
Rust module already uses. No language model is asked: the same example always
gives the same rule, and the user can read and correct it.

## One abstraction for files and programs

**Decision.** All access to files and all programs go through `retrowork-host`: a
place with a file system, works that run at the place, and a connection to a helper
program that runs the same works. A project on this computer, on one reached through
SSH and in a container differ only in the route to the place.

**Why works and not a remote file system.** With one message per file a project of
228 files takes about seven seconds to read over a line with a delay of 30 ms, and
35 ms with one message for all. Git, the search and Cargo's data need many files for
one answer, so the code that needs them runs beside them and sends the answer.

**Why the window's thread gets no place.** A file on a slow disk or another computer
can take seconds. A module can only ask and is called back, so it cannot hold up the
window by accident.

**Why a `FileSystem` of our own.** Saving without loss needs links, owners,
permissions, extended attributes, the identity of a file and locks. The `vfs` crate
has none of them and takes only names in UTF-8. `sys_traits` describes the calls of
the system but has neither watches nor a file system in memory with all of these.

**Why a tab opens before its file is known.** Finding out whether a path leads to a file
that is open already needs the disk. A window that waited for that would stand still for
as long as a network drive needs. So the tab comes first, and gives way if the file
turns out to be open.

**Why settings count before they are written.** The window has the texts of its
configuration files at hand, so a click on a switch shows its effect at once. Writing
comes after that, and is taken back with a message if it fails.

**Why providers and languages are at both ends.** The window needs the provider of a
build tool to name and offer its actions at once, and the works need it to read what the
tool prints beside the files. A provider has no state, so each end has its own copy of
the same code, and only the ID travels. A protocol for providers would have to carry
every line of output twice.

**Why a watch and a tool are works, and not calls of the file system.** What a watch
sees and what a tool prints is put together beside the files, so that a build with a
hundred thousand lines or a checkout of a branch costs the connection a few messages.

**New files get the usual rights.** They were readable by their user only, like the
temporary files that they came from. A new source file that a colleague, a web server or
a container cannot read is no safer, only broken.

**Why a helper that is copied, and not a server that is installed.** Nobody has to install
it there or keep it at the version of the window, and the other computer needs no way to
the Internet. The helper is one file that RetroWork has with it and sends over the
connection that it needs anyway. It is linked statically with musl, so it runs on every
Linux of the processor, also in a container that has nothing but a shell.

**Why the helper keeps the memory allocator of musl.** It is slow when several threads ask
for memory at once. A search through 84,000 files first took four times as long as now,
because every file got memory of its own. Each thread keeps one buffer now, which also
helped the search on the user's computer. Walking through those files takes 0.33 instead
of 0.24 seconds. The usual replacements are written in C and need a compiler for each type
of processor, and those in Rust are young.

**Why an installation builds one helper.** It is the one for the type of processor of its
own computer. All containers of that computer have the same type, and so have most
computers that a user reaches from there. Another one takes as long to build as the
first, so it only comes with `--all-helpers`.

**Why the modules have a feature `window`.** The helper used to compile all views and
commands with the works, only for the linker to throw them away. Without them, and with
the settings below, a clean build on the gate host takes 3:39 instead of 6:26 minutes, and
the helper has 16.8 instead of 20.3 MB. A second crate for the works of each module would
do the same, but there would be some fifteen more crates, and what a module shares between
its two sides would have to be public. A work that uses something of a window does not
compile without the feature, and the gate runs Clippy on the helper in that form. Some
types that both sides share have methods that only the window calls. There the crate allows
code that nobody uses when it is built without the feature, because a new method for a
view must not break the helper. With the feature the compiler still finds such code.

**Why the works pass on the messages of a debug adapter as JSON.** Only the window looks
into them. When the works read them as the types of the crate `dap`, that alone was 40 %
of the code that the compiler generated for the platform.

**Why the helper is compiled in few pieces.** Cargo splits each crate of a release build
into 16 pieces to use more cores. Each piece has its own copy of generic code, so the
platform took 88 seconds of processor time instead of 24. The helper has almost 300
crates, which keep the cores busy without that. Only Projects, which is finished last,
has four pieces.

**Why the user's own `ssh`.** It knows the user's keys, agent, jump hosts and settings. A
library would know a part of them and would have to be kept safe by us. Only the limit for
an attempt is ours. `ConnectTimeout` also counts the time in which the user types a password
for a jump host, and does not count when the network goes away while they log in.

**Why the stream outlives its connection.** A laptop that sleeps or changes its network
loses the connection many times a day. If works ended with it, a build would be killed, a
terminal lost and a half-sent save would leave the user in doubt. `mosh` and
`EternalTerminal` solve this for terminals, also with a process that stays there. Both
have to be installed there and need a port of their own.

**Why the program `devcontainer` makes the containers of projects.** It comes from the
authors of `devcontainer.json` and knows all of that format: images, Dockerfiles, Compose
files, features, and commands at several times. Reading a part of the format ourselves
would make containers that differ from those of other editors. The program is only needed
on the user's own computer, and only for this. RetroWork enters the container that it made
as any other one, and does what the format leaves to editors: it forwards ports and stops
the container.

**Why no question before a container is made.** Its description can run commands on the
user's computer, as a build script does. As with a build, the user has asked for it.

**Why `devcontainer` gets a `podman` of ours.** It starts `podman events`, then the
container, and waits until the first one tells of the second. When Podman has to read the
journal of the system from the disk first, it begins to listen too late, and the program
waits for ever. A script of a few lines makes Podman tell what has happened since it was
called.

**Why a container has the data of a linked worktree at the same path.** Git names their
folder with an absolute path. The program `devcontainer` has an option for this, but only
for relative paths, which Git writes only on request. In the container, the worktrees of
the user's computer seem to be gone, so Git is told not to clean up after them.

**Libraries.** `yamux` carries many streams over one connection, each with its own
limit on what is under way, and needs no runtime. `cbor4ii` writes the messages: it keeps
the names of fields, as JSON does, and reads what a type asks for. `rmp-serde` looks at
each value to find out what it is, with a copy of that code for each type that is read.
With `cbor4ii`, and without a copy of the code around it for each work, the compiler
generates 31 % less for `retrowork-projects` (3.75 instead of 5.45 million lines of LLVM
IR), and lists of 80,000 paths are written and read at least as fast. `cbor4ii` writes
the `null` of a JSON value as an empty list, so JSON values travel as text, and bytes have
to be marked with `serde_bytes`. `ciborium` keeps `null`, but takes twice as long to read.
`minicbor-serde` has the same trouble with `null`, and a license that `scripts/about.toml`
does not accept. `postcard` and `bincode` cannot read values whose form is only known in
the message, such as types that leave out fields. `remoc`, `tarpc` and `irpc` bring calls
and streams of their own, but need Tokio, which nothing else in the application uses.
`async-channel`, `async-executor`, `async-io` and `futures-lite` serve the connection;
GPUI brings them along. `proptest` compares the two file systems with random
sequences of operations in the tests. `sha2` names a helper after its content, so that a
copy that was interrupted or changed is never run. `signal-hook` lets the supervisor of a
debugger hear that it is to end; nothing safe in the standard library does that.
