# Decisions

## Search libraries

Status: disposable prototype implemented, 2026-11-18; performance acceptance pending.

The first Search plugin finds files only. Use the high-level
[Nucleo](https://github.com/helix-editor/nucleo) crate for fuzzy matching and its
background workers. It is used by Helix and provides Unicode-aware matching.
It is an in-memory candidate matcher, not a persistent full-text index.
Use [ignore](https://docs.rs/ignore/latest/ignore/) for file traversal and ignore
rules. Keep project ownership and relative paths attached to candidates.
Do not implement a matcher, ignore parser or indexing engine locally.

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

**Decision.** Use Nucleo for fuzzy matching, `ignore` for traversal and ignore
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

## UI stack: GPUI through GPUI Kit 0.10.0

Status: accepted for the foundation, 2026-11-17.

**Decision.** Use GPUI through the `gpui-kit` crate, pinned to `=0.10.0`
(imported as `gpui`). It brings the matching GPUI snapshot `gpui-pre =0.3.12`,
`gpui-base` and `gpui-component` 0.10.0, all Apache-2.0. `Cargo.lock` is
committed and every gate uses `--locked`.

**Why.** GPUI is the toolkit chosen for the project. GPUI Kit pins a GPUI
snapshot together with a component library tested against it, and ships a
UI test harness that dispatches real pointer and key events through GPUI's
hit testing and focus. The official `gpui` crate on crates.io (0.2.2) is
much older than the snapshot the components need.

**Checked by building and running, not only by reading.**

- The pinned set resolves and builds on Fedora 45 with Rust 1.99.1.
- GPUI on Linux links `xkbcommon-x11`; the development package is required.
- The demo runs as an X11 client of a nested Xwayland and renders with Vulkan.
- XTEST input reaches GPUI windows and the X server returns rendered pixels
  for screenshots.

**Used from the kit.** The text input (`Input`, `InputState`) for the filter
field, and the theme. Menus, tabs, tree, table and docks are drawn by the
workbench with plain GPUI elements, because each needs a stable semantic id
and a NetBeans-like look; replacing them with kit components later is
possible.

**Accepted risks.**

- The GPUI snapshots are published by one person's crates.io account and
  change often; an upgrade is a deliberate change of the pinned set, followed
  by `bash scripts/check.sh`.
- GPUI needs a Vulkan driver (software lavapipe works).
- No Zed editor code is used or copied; the workbench is written against
  GPUI's public API.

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

**Decision.** The Cargo view edits the options that Cargo's Build, Run and
Test commands already accept (`release`, `profile`, `workspace`, `features`,
`arguments`) and stores them per project in the Projects workspace, so the
toolbar, menu and shortcuts use them. Typed program and test arguments are
split with [shlex](https://docs.rs/shlex), which follows POSIX shell quoting
and was already in the dependency tree; the arguments then reach Cargo as
separate argv entries, never through a shell. Profiles are dev, release or a
typed name, because `cargo metadata` does not list profiles; features come
from `cargo metadata`.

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

**Limits.** Places are known for failures (from the panic message) and for
documentation tests (from their names), not for passing unit tests. With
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
