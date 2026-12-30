# Project workspace

## Next requirements

These requirements were requested on 2026-11-18. File finding is implemented, and
projects can declare generated roots; the rest is not implemented yet.

- Generated sources are first-class project content. Providers should identify
  their origin and owning unit, show a separate Generated Sources category, and
  warn that edits can be overwritten. Keep them navigable for diagnostics and
  offer explicit inclusion in search. Do not equate every ignored file with
  generated code, or infer generation solely from a directory name.
  Today a project declares generated paths as roots in the `generated` group of
  `.retrowork/project.toml`; the tree shows them as Generated Sources and the
  File Finder hides them until asked. Provider-reported origin and unit
  ownership remain to do.
- Package/module navigation should present the language structure compactly,
  with project and build-unit ownership visible. Rust modules can be inline,
  conditionally compiled or mapped to other files; Go packages and modules are
  different concepts. Reuse language tooling instead of inventing a parser or
  treating directory hierarchy as authoritative. Keep ordinary files accessible
  when language information is unavailable.
- Tree rows need consistent icons from the existing UI library. Project roots
  and the active project should be visually distinct from folders, packages,
  source files and build targets. Icons must supplement text labels.
- File finding is implemented as the File Finder plugin (see [status](status.md#file-finder-plugin)).
  Content search follows separately; see the search-library evaluation in
  [decisions](decisions.md).

Acceptance needs real UI interaction evidence for filtering and opening results,
including duplicate names, ignored/generated content policy, rename/deletion,
project closure. Performance gates remain suspended until
exclusive host access is available.

## User workflow

File > Open Folder opens the system folder picker and is the only command that
opens a folder. What the folder holds decides what happens:

| Folder | Result |
|---|---|
| has `.retrowork/project.toml` | opens with that configuration |
| has a configuration that is invalid, unreadable or names a missing provider | stays closed; the file is left alone |
| unconfigured Cargo workspace or package | opens through Cargo discovery; no configuration is written |
| unconfigured Ninja project | discovery, then `.retrowork/project.toml` is created |
| unconfigured folder without a build tool | `.retrowork/project.toml` is created for a Files project |
| already open | its project becomes active, even while its build manifest is broken; a configuration that cannot be used is reported each time, and the last valid one stays in effect |

If both Cargo and Ninja match an unconfigured folder, Cargo opens it. The
first shared build or run configuration saved for an unconfigured Cargo
project creates its `.retrowork/project.toml`.

Opening never rewrites the build tool's manifest or moves project files. A failed discovery or cancellation before publication leaves no configuration
behind. Once atomic publication begins, Stop reports that opening is finishing;
it cannot report cancellation after successfully creating configuration. Existing configurations are never
overwritten. A failure names the folder, the reason and how to retry: Retry
Discovery in Project Health, or File > Open Folder again.

GPUI's `prompt_for_paths` delegates folder selection to the operating system
(desktop file chooser portal on Linux). RetroWork implements only the asynchronous
result handler. Headless tests simulate platform cancellation; native tests operate
the installed system chooser with OS input on an isolated test display.


Opening adds a project to the current window. Opening its canonical directory
again selects the existing project. Closing a project removes its workspace
membership without deleting files or configuration. Commands use the selected
project and its selected unit/target; selection in one project cannot redirect
another project's running task or diagnostics.

## Configuration and ownership

`.retrowork/project.toml` is portable project metadata intended for version control.
It contains a schema version, display name, provider ID and optional logical-root
mappings. Paths are relative to the configuration's project directory. Unknown
schema versions fail with an explanation and remain untouched. Invalid paths,
duplicate IDs and malformed data fail before the project becomes active.

Build manifests remain authoritative for packages, targets, dependencies and
build behavior. Configuration customizes organization; it does not duplicate the
Cargo, Ninja or future Maven/Gradle/Go models. User-local window layout and open documents belong to application session state,
not the shared project file. Open project membership is currently window-local
and is not restored across restarts. A new configuration is published with a
non-overwriting atomic step after successful validation and discovery.

The platform remains independent of project formats. Projects owns configuration,
workspace membership, logical navigation and action selection. Providers own
build-tool discovery, semantics and suggested logical roots. The workbench requests the system picker and routes results back to the requesting plugin.
A filesystem browser must not become special Cargo logic inside the workbench.

## Logical project structure

Projects opens a Cargo workspace as a tree of member packages. Package rows show
the targets named by Cargo metadata and the package's dependencies. Disclose a
target to browse its Rust modules in the active build configuration. Open a
module's implementation from its row, or choose **Open Declaration** to jump to
the declaration that owns it.

Files has a disk root for each open project. Disclose a directory to read its
children, including hidden entries and ignored build outputs. Open, create,
rename and delete files from their context menus. Both views open the same
editor buffer and show diagnostics on the relevant rows and their parents.

Other providers can group files under conventional or explicitly configured
roots in Projects and keep their existing actions. Directory reads in both views
are bounded and run off the interaction thread. The browser omits symlink
entries to avoid following links outside the project or introducing cycles.

## Text viewer

Opening a source or documentation file creates or selects a document tab. The
source editor supports editing, undo/redo and background Save: monospaced text, line-number gutter,
current-line indication, selectable/copyable text, horizontal and vertical
scrolling, keyboard navigation and line/column status. Diagnostic navigation
selects and reveals the requested location. It must not follow the bottom of the
file like a streaming Output panel. Closing and reopening releases the old buffer
and restores the intended navigation location. Editing and saving are separate
features; the UI must not imply that typed changes are saved.

## Implementation and acceptance

1. Introduce versioned configuration and one open service with atomic publication,
   bounded I/O and tests for cancellation, malformed files and existing metadata.
2. Replace the single current project with stable project sessions and independent
   selection/output/diagnostic state. Preserve identity in queued completions.
   Keep the existing one-running-task admission rule explicit for this version.
3. Use the system folder picker for one Open Folder command, and Close Project.
4. Add provider logical-root contributions and lazy grouped navigation.
5. Add a distinct source-viewer model and renderer rather than extending log output
   behavior with project-specific branches.
6. Exercise actual pointer and keyboard flows for opening configured,
   fresh, repeated and unusable folders, cancelling, opening two projects, switching action targets,
   closing/reopening, grouped file navigation and viewer selection/copy/navigation.
   Keep screenshots, matching snapshots and traces. A change does not add a negative control. Run the full local gate and report coverage scope explicitly.

Performance benchmarks stay suspended. No CI, ktask execution, commits or pushes
are part of this work.

## Configuration example and current limits

```toml
version = 1
name = "My application"
provider = "cargo"

[[roots]]
group = "sources"
path = "src"

[[roots]]
group = "tests"
path = "tests"

[[roots]]
group = "documentation"
path = "docs"

[[roots]]
group = "project-files"
path = "Cargo.toml"
```

Omit `roots` to use the provider's suggested roots. Explicit roots replace those
suggestions. Names use `sources`, `tests`, `resources`, `libraries`,
`documentation`, `project-files` or `other`; paths must stay inside the project.
Missing paths are omitted. Configuration is limited to 64 KiB and 128 explicit
roots. A folder without a build tool uses `provider = "projects.files"`; its
standard source/test/documentation directories are recognized, and extra files
can be mapped explicitly. It has no build actions.

Providers can override `ProjectProvider::logical_roots`. Cargo uses these roots
for path classification and presents metadata in Projects. Ninja uses its
conventional roots in Projects. Open Cargo members through their workspace
root. An edit of the TOML counts as soon as it is saved, also for the logical roots.

Build, run and test configurations are `[[build]]`, `[[run]]` and `[[test]]` tables of
the same file. Run > Edit Configurations… edits them and keeps comments; hand edits
take effect at once, and a file with errors leaves the last
valid configurations in effect. A run or test configuration whose target is missing is
no error; it is kept and cannot run until the target is back:

```toml
[[build]]
name = "Release"
profile = "release"
features = ["app/fast"]
environment = { RUST_LOG = "info" }

[[run]]
name = "server"
unit = "app"
target = "bin:app"
arguments = ["--port", "8080"]
working-directory = "app"
build = "Release"

[[test]]
name = "Quick"
units = ["app", "core"]
tests = ["tests::parses", "tests::prints"]
arguments = ["--include-ignored"]
build = "Release"
```

A build configuration's `name` and `environment` belong to Projects; the
other keys belong to the provider. Cargo accepts `profile`, `features`,
`all-features`, `no-default-features`, `target` and `cargo-arguments`. A run
configuration names its target by unit and target id; `build` pins a build
configuration, otherwise the active one is used. With `terminal = true` its
program runs in the Terminal view after it is built.

A test configuration needs only a name, and then runs the tests of the whole project.
`units` limits it to some units. With exactly one of them, `target` limits it to one of
its targets, and `module` to one module of that target. `tests` lists single tests by
the names that Test Results shows; it goes with everything but `module`. `features` are
what the tests need besides those of the build configuration. `arguments`,
`working-directory`, `environment` and `build` are as for a run configuration, and the
arguments go to the test harness. A table that names more than one run can have, such
as a target of two units, is kept like one whose target is missing.

The active choices and
values of this machine are not stored here.

Project navigation rejects directories above 2,000 entries, admits at most four pending
reads per project, and stops admitting reads once 20,000 paths are cached. Pending
reads may add up to 8,000 further paths. Symlink children are omitted. Source files
use the editor's existing bounded UTF-8 loader.

## Reuse and review findings

GPUI already provides both system folder selection and a native editor. The
workbench delegates to those facilities. Projects handles directory enumeration.
The reusable platform carries a small picker
request and a source-view model, while Projects owns validation of the opened folder.

Project identity must follow asynchronous output and navigation results. Switching
projects cannot retarget a running task; invalid selections are checked before
changing the active project. Closing a document also drops its workbench editor
state. Opening has an explicit publication boundary so cancellation cannot be
reported after metadata has already been committed.
