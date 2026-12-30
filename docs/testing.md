# Testing

Performance testing is suspended until exclusive host access is available. `bash scripts/check.sh` runs all other gates; `cargo run --release -p retrowork-testkit --bin retrowork-perf` remains available for explicitly requested exclusive-host runs with unchanged budgets.

## Tiers

Each tier says exactly what reaches the application. Do not describe one as
another.

| Tier | Where | Input enters at | What it proves |
|---|---|---|---|
| Unit and contract tests | `crates/platform`, `plugins/*` | function calls | Module resolution, activation, commands, persistence, packages, parsing, filtering, statistics. |
| Process-plugin tests | `crates/platform/tests/process_plugin.rs` | real child processes | Deadlines, overload, floods, crashes, shutdown cleanup against misbehaving shell-script plugins. |
| File system tests | `crates/host/tests/files.rs` | function calls, real files and `Memory` | Both file systems behave the same: links, permissions, exclusive creation, atomic replacement, locks, watches, and random sequences of operations. |
| Work tests | `crates/host/tests/work.rs` | function calls; a helper at the other end of a socket pair | Works behave the same in this program and at a helper: answers, events, requests, back pressure, cancellation, panics, a broken connection, shutdown. |
| Helper tests | `crates/host/tests/{line,session,ask}*`, `apps/helper/tests/helper/` | real processes, another home folder as the other computer, the real `ssh` with a private `sshd` that opens no port | A computer gets the helper once; works go on while the connection is gone, and nothing is lost or doubled when it is back; a session that is over, a computer that cannot take the helper, and a shell that prints or fails say what is wrong; `ssh` asks the user for a passphrase and about an unknown computer; the helper knows all works of the window. A window works in a real container of `podman`, and in one that a project describes; a script stands for the program `devcontainer`. These tests run in namespaces of their own, so they reach no container of the user and leave none. |
| Tests of edits across files | `crates/platform/tests/workspace_edit.rs` | platform API, files in memory | An edit is interrupted before each of its changes, while the disk keeps everything, only what was synced, only new names or only new contents; the next start finds all of it or nothing. The disk refuses each change in turn, for the edit and for its undo. Changes by other programs before, during and after an edit stay. Unsaved texts of open documents come back once. |
| Task-runner tests | `crates/host/tests/task.rs` | real child processes | Streaming, line limits, backpressure, process-group cancellation, `SIGKILL` escalation also after the leader exited, leftover descendants killed at task end, drop after the leader exited, capture size limits, one deadline when a child or a detached process holds the pipes, and merged standard output and error keeping their write order. |
| Projects contract tests | `plugins/projects/tests/projects.rs` | platform API, shell-script provider | Opening, failures, scope, task states, bounded output, diagnostics to source lines, cancellation; build and run configurations: selectors, local state across restart, every dialog edit, comments kept in the shared file, refused deletions, hand-edited errors keeping the last valid set, a failed second write leaving both files and what is in effect unchanged. |
| Cargo tests | `plugins/cargo/tests/cargo.rs` | platform API, real `cargo` | Discovery, build, run, test and diagnostics on copies of `fixtures/projects`, offline; build and run configurations reaching the commands (profile, features, target triple, Cargo arguments, pinned build configuration, arguments, working directory, machine-local environment), manifests left unchanged, hand-edited configurations refused with their name and reason, Cargo arguments that override settings refused, a test started in its run configuration's working directory, Test Results with the output of the selected test and the places of failures, reruns that keep the package and run only the failure's target, reruns that replace the run's filters, a same-named test rerun in its own target and an ambiguous selection refused, and a stopped test run. |
| Ninja tests | `plugins/ninja/tests/ninja.rs` | platform API, real `ninja` and C compiler | Discovery, shared actions, custom Clean, missing targets and invalid options. |
| Language server tests | `plugins/language-server/tests/language_server.rs` | platform API, scripted fake server | Start-up parameters, document versions, Save As, close, requests, cancellation, outdated and restarted answers, crashes, start failures, a server that stops reading, shutdown; diagnostics with UTF-16 columns, stale, foreign, unversioned and excess diagnostics, and diagnostics after restart and Save As; definitions in another project and in the open document, references that follow later edits, nested and flat symbols, withdrawn and outdated searches, invalid answers and availability; a closed `.rs` file in another project, with a non-BMP character before the target, opens at the exact character column from a UTF-16 server, also after its file changed; version 1 diagnostics delivered after version 2 was sent reach neither the session nor Problems, and a server that offers pulls is asked for current ones; an empty answer replaces listed results. Unit tests in `navigation.rs` go to listed lines after edits and back to the search, and deliver read results after the asking document was edited, renamed or closed and expect no rows and no opened target. `files.rs` supersedes a blocked job three times with a controlled reader and expects one look at a time, the old job stopped and only the newest delivered, and a cancelled job stops without a newer one. With that reader, `navigation.rs` holds the look at a linked definition while the UI runs another command, then expects the linked file's document at the exact column; it starts a symbols search while a references search waits on its first file, then expects the second file never read and only the symbols listed; and it changes the file of a definition while the worker is held, then expects the cursor at the definition where it is now. `crates/testkit/src/evidence.rs` removes single checkpoint files, report entries and outcomes from a complete bundle and expects each to fail the evidence check. A definition reached through a symlink opens the linked file's document at the exact column, also when it is already open. |
| Local history tests | `plugins/local-history/tests/local_history.rs` | platform API, real files | The texts before and after each save, a change by another program, the text of a closed file that something replaced, stepping through the versions, restoring one as an unsaved edit, and the versions of a moved file after a restart. |
| Rust tests | `plugins/rust/tests/rust.rs` | platform API, real `rust-analyzer` | Unsaved edits reach rust-analyzer before and after a restart; after shutdown it has been stopped and reaped. An unresolved module is reported as an error at its place; the definition of a function in another package opens there, its references and the document's symbols are listed. |
| Headless GPUI | `crates/testkit/tests/headless/` | GPUI test platform events | The real `Workbench` with real layout, hit testing, focus and key dispatch. Nothing is drawn to a screen. The check sets `RETROWORK_TEST_HELPER=0`, so all works of the projects go through a connection as if they were on another computer. A larger number makes each message take that many milliseconds. |
| Native E2E | `retrowork-e2e` (`cargo run -p retrowork-testkit --bin retrowork-e2e`) | X server events from XTEST | The demo executable in a real window on a private X server: one scenario for each everyday Rust workflow, with real rust-analyzer, Cargo, GDB and Git, and the installed application when packaging changes. |
| Injected E2E | `retrowork-e2e --input injected` | GPUI event dispatch inside the running app | Same scenarios without the X input layer. Diagnostic only; not part of the gate. |
| Performance | `retrowork-perf` (`cargo run --release -p retrowork-testkit --bin retrowork-perf`) | XTEST and direct calls | Release build against budgets; see [quality.md](quality.md). |

## Scenarios

User workflows are written once in `crates/testkit/src/scenarios/` against
the `Ui` driver interface. Each scenario is one value, `SCENARIO`, in a module
named after it: its name, what it proves, the packages it checks, what its
application starts with, its steps and, for a native scenario, the checkpoints a passing run must
record. `scenario_modules!` in `crates/testkit/src/scenarios.rs` lists the
modules by tier; the native list, the headless tests and the scenarios whose
evidence is required are all derived from it, and the build fails when a
module is not named after its scenario or a native scenario declares no
checkpoint. Helpers that several scenarios share live in the other modules of
that folder, and those of the headless suite in its `window` module. A scenario or a
headless module uses nothing from the module of another one: the
[quick check](quality.md#the-quick-check) runs only what changed itself. A scenario can only send raw input (click a
position, press a chord, type text) and observe the window (element snapshot,
trace). It cannot call commands or handlers, so it passes only if input
travels the real route. The native driver sends the motion and button events
of one click or double click together and then waits once for the X server:
GPUI counts a press towards a double click only when it handles it within
400 ms of the previous one, so presses sent one round trip apart could be
split by a slow frame on a busy host and arrive as two single clicks. A
right-click is the motion, a button 3 press and its release sent the same
way.

Each scenario runs in one tier, and no behaviour is tested in both. The
native tier keeps one scenario for each everyday workflow of the
[Rust MVP](status.md#rust-mvp-support); the `native` list of the registry
holds them, in the order the runner deals them to its workers:

| Workflow | Native scenario |
|---|---|
| Open and edit with analysis | `rust-analyzer-diagnostics-and-navigation` |
| Build, run and test | `cargo-configuration-and-test-results` |
| Debug | `debug-rust` |
| Search | `project-text-search` |
| Git review and commit | `editable-git-change-review` |
| Restore and recovery | `session-restore-across-restart` |
| Settings | `settings-precedence-and-live-reload` |
| Projects on another computer | `projects-on-another-computer` |

Every other scenario is in the `headless` list and runs only headless, as a
test named after its module in `crates/testkit/tests/headless/main.rs`; the
other modules there hold the headless tests of their own, by feature.
Neither tier keeps tests of rare cases, exact wording or layouts at unusual
window sizes, or tests that take longer than 15 seconds without being the
only check of their workflow; such cases belong in unit and contract tests.

`installed-application` installs a release build with `scripts/install.sh`
and checks it outside the checkout. A full native run leaves it out, and
`--only installed-application` runs it. The gate runs it only when the
install script, the application crate in `apps/demo`, or a Cargo manifest or
lock file outside `fixtures` differs from where the branch left `main`.
Changed lines that only set a version do not count.

The native `cargo-configuration-and-test-results` scenario opens its fixture
through the system picker. It tests a package with Alt+F6, reads what a failed
test printed beside Test Results, opens the failure's place from there, reruns
failed tests from the Run menu after another package was selected in Projects,
opens the configurations dialog with Alt+Shift+F10 and adds a feature to
Release, makes Release active from the Run menu, tests with the toolbar,
repeats that with Rerun Last on the toolbar while Debug is active, reruns one selected test with Shift+F6, creates a run configuration with
arguments, a machine-local variable and a pinned build configuration, runs it
with F6 and checks what the program received, renames, duplicates and deletes
run configurations, switches run configurations from the Run menu and both
toolbar selectors, and stops a test run that never finishes.

A headless editing test types into the actual editor, in a document with text
and in an initially empty one, keeps the tab open when a dirty close or Exit
is cancelled, and checks undo and redo. The `doc.save-state` probe exposes
Saved, Modified, Saving and save errors. Filesystem tests use the installed
`setfacl` command to verify preservation of access ACLs and removal of
unwanted inherited ACLs during replacement.

Discard confirmation uses the component library's actual modal and buttons.
The headless editing test covers Escape, pointer cancellation, blocked input
behind the modal, explicit discard and cancelling a multi-document quit.
Contract tests reject consent for newer revisions, saves in progress and
already closed documents. Modal checkpoints paint the existing automation
frame marker above the backdrop so its shading cannot hide the evidence.

Save As tests cover no-clobber publication, unchanged originals, deferred
session completion, edits arriving during a save, resource reservations,
failed/stale results and persisted destination changes. The headless picker
test validates cancellation and document-bound responses using GPUI's test
platform; it does not claim to operate an OS dialog.

Save All tests cover multiple projects, inactive source tabs, concurrent Save As,
independent disk-conflict failures, and retrying a captured document while another
tab is active. Headless controls exercise both its shortcut and menu item.
Write errors must retain edits and identify the file in Output.

Reload tests reject stale consent, newer edits during reads, concurrent writes,
changed file targets and read-only replacements. Integration tests cover missing
files, retry and saving against the reloaded baseline. Headless UI tests operate
the menu and discard controls while the fixture changes on disk, cancel and
confirm Reload from Disk, and check that Undo cannot restore the discarded
buffer.

External-change tests cover the watched files (modification, deletion, atomic
replacement, unrelated files, a shared folder and its end), the session rules (clean
refresh, retained edits with a visible conflict, deletion, own-save echo and stale
looks) and the editor through real files. A headless test shows the conflict state in
the editor while the buffer keeps its text.

Tests hold a work at the point that matters instead of waiting for a moment to come:
`Guarded::pause` stops the first use of a file that a condition describes, and
`Paused::has_come` tells the test that it is there.

Rust highlighting tests check that the editor module names the language of
`.rs` files and drops it after Save As to a `.txt` name, that the bundled
grammar colours keywords, strings and comments around a syntax error without
splitting multi-byte characters, and that closing a document releases its
editor while a background parse is pending. A headless test types incomplete
code and Unicode into a file too large for a synchronous parse; GPUI's test
clock never lets the background parse finish, so the typed text appearing shows
input does not wait for it.

Crash-recovery tests cover the writer interval, bounded reads, session
recovery outcomes (restored, already saved, stale conflict, rejected while
edited or saving), and the platform contract against real files: termination
without shutdown, a single offer, restore with the same document kind,
resource and path, discard, unrestorable entries kept for the next start,
corrupt, newer and unreadable files, the 32 MiB limit and write failures.
A regression restores 12 MiB of U+0001 in two documents, about 72 MiB once
escaped, with their identities and unchanged files; a stored file over the
limit is set aside unread. A stale restore stays a conflict after a second
interruption. Child processes of the test binary check that a live session
in another process is never offered while a killed one is, with each
session keeping its own text, and that recovery files and locks are created
and replaced with mode 0600 under umask 022. Two interrupted sessions of
20 MiB each stay recoverable through another interruption and a restore,
with every file within the reader's limit. Discovery that sees a lock before
its session publishes still takes the published file over, only an orphan
lock is removed, and files that merely resemble recovery names keep their
names and bytes. The 20 MiB regression also closes the over-budget
document with a confirmed Discard and keeps a rejected version of the same
file. A restored copy survives when the snapshot that would replace it is
never written, because a directory occupies its file name and an
over-budget edit supersedes it; that obstacle fails the rename whatever the
process's privileges. A writer test transfers one of two documents from an
adopted file across several writes and checks that the transferred entry is
released once, the file keeps only the other, and both stay recoverable. A baseline that is not a digest sets its file aside, and new
edits stay recoverable. State files above 16 MiB round trip. Projects tests restore through the real asynchronous loader before and
after load, keep text for read-only and missing files, and keep text that a
source with newer edits rejects. Headless tests operate
the dialog's Restore and Discard buttons and Escape, and check that shortcuts
behind the modal do nothing.

Tests of texts that cannot be restored use files whose path became a symlink to another
file with the same text, including a target whose name is not valid UTF-8. They check
that the other file stays clean and unsaved, that a path that is taken keeps the text
through a restart, and that a new file receives exactly that text, which then goes.
Headless tests do the same with the dialog.

The File Finder plugin has unit tests for traversal, ignore rules, bounds and the
worker, and integration tests through the platform with real projects and real
filesystem notifications (duplicate names, generated policy, create/rename/delete,
ignore changes, project closure, stale and vanished files). A headless GPUI test
runs the whole Find File workflow with pointer, keyboard and menu input. The
module is inside the line-coverage scope.

On a shared desktop, prefer an isolated Xvfb display through
`RETROWORK_E2E_DISPLAY`, with its cookie supplied through `XAUTHORITY`.
Desktop activity can disturb nested Xwayland: an injected `r` has arrived as
`super-r`, and screenshot and frame matching have failed. This is
environmental interference, not proof of a matcher failure. Nested Xwayland
keeps host modifiers after its window loses the host's focus, so before each
chord the native driver presses and releases any Shift, Control, Alt or Super
key the X server reports held, and fails if a modifier stays held.
On Xvfb the application renders with Mesa llvmpipe. These are real XTEST
interactions and software-rendered UI checks, not GPU performance
measurements.

Scenarios find controls by semantic id and click the centre of their visible
part. They wait for observable conditions with a deadline, never for a fixed
time. To read a tooltip they rest the pointer on its item until it appears;
the headless driver advances its clock by the tooltip delay. Ids:

| Id | Element |
|---|---|
| `menu.<menu>`, `menu.<menu>.<item>` | menu title or row that opens a menu, item of the open menu |
| `menu.<menu>.<item>.<choice>`, `menu.<menu>.<item>.<command>` | choice in the open submenu, and a command that changes the choices |
| `context.<context>`, `context.<context>.<item>` | open context menu (`editor`, `tab`, `tree.<view>`, `list.<view>`, `view.<view>`) and its item |
| `palette.query`, `palette.count`, `palette.empty` | command palette's search field (value is its text), count of matches and no-match hint |
| `palette.item.<entry>` | palette row: label is the menu path, value the shortcut; selected while highlighted |
| `palette.pin`, `palette.hide`, `palette.button`, `palette.shortcut` | buttons of the highlighted palette row |
| `palette.hidden` | palette button that lists the hidden commands, and leads back |
| `view.<view>.query`, `view.<view>.row.<n>` | search field of a list over the window such as Find File (`finder.files`), and its rows: label is the name, value what follows it; selected while highlighted |
| `view.<view>.summary`, `view.<view>.empty`, `view.<view>.command.<command>` | line below such a list (`busy` until the rows answer the typed text), its hint without rows, and its buttons |
| `shortcut.command`, `shortcut.keys`, `shortcut.message` | shortcut dialog: its command, the field that waits for keys (value is the shortcut), and what those keys do now |
| `shortcut.save`, `shortcut.cancel`, `shortcut.remove`, `shortcut.default` | buttons of the shortcut dialog |
| `doc.shortcut-search`, `doc.shortcut.<entry>` | search field and a row of Keyboard Shortcuts; a row's value is the shortcut in each scope |
| `doc.caret` | caret of the active source, where a right-click on that place aims |
| `doc.crumbs`, `….<n>` | line above a text, valued with all its parts; a folder in it or the file |
| `doc.crumbs.code.<n>`, `….<line>` | a piece of code around the caret, and the one at `line` in its list of those beside it |
| `doc.occurrences` | first 32 places marked for the name at the caret as `line:column`, followed by `writes` where its value changes |
| `toolbar.<item>` | toolbar button or selector; a button's value says what it would start, a selector's is its choice |
| `toolbar.<item>.tooltip`, `toolbar.<item>.unavailable` | shown tooltip; why the selected choice cannot run |
| `toolbar.profile` | selector of the profile, at the right end of the toolbar |
| `toolbar.<item>.<command>` | a command that changes the choices of a selector, after them in its dropdown |
| `toolbar.<group>.<n>`, `toolbar.<group>.add` | button at position `n` of a group that the user made, whose id is `own.<number>`; the button that adds the first one |
| `context.toolbar.buttons.<group>` | a group of toolbar buttons in the menu of the toolbar, selected while it is shown |
| `dock.<left\|left-lower\|bottom\|right>` | shown dock or left pane |
| `dock.<location>.tab.<view>`, `dock.<location>.close` | docked view tab, and the close button on the front one |
| `dock.<location>.target` | the place that takes a view, drawn while the pointer carries its tab |
| `doc.target`, `doc.target.<right\|down>` | the same for a document: the other editor group, or the place of a second one |
| `dock.<bottom\|right>.more`, `….more.<view>`, `….hide` | button that lists every view that can be in the dock, a view in that list, selected while it has a tab there, and the button that hides the dock |
| `view.<view>.action.<command>`, `….<choice>` | button of a view beside the tabs of its dock, and an item of the list that it opens |
| `view.<view>.node.<node>` | tree node; value `expanded`, `collapsed` or `leaf` |
| `view.<view>.field.<field>`, `….problem` | field of a form or above a list, valued with its text, choice, or `on` or `off`; a covered text is `hidden`; why its last value was refused |
| `view.<view>.field.<field>.<n>` | option of such a field: a row of its open list, or a check box |
| `view.<view>.field.<field>.reset` | button that gives a field its default |
| `view.<view>.form.title`, `….form.problem` | what a form is about, and what went wrong with it |
| `view.<view>.summary`, `….problem` | text behind the fields above a list: what it shows, or why the fields make no sense (`busy` until the rows answer the fields) |
| `view.<view>.button.<action>` | button beside the title of a form, behind the fields above a list or below a tree |
| `view.<view>.typed` | what the user typed to find a node, labelled with the number of nodes found |
| `view.<view>.row.<n>` | table row; value is its cells joined by tabs |
| `view.<view>.stacked.<n>` | top cell of a row that stacks its cells in a narrow dock |
| `view.<view>.prop.<name>` | property row |
| `view.<view>.lines`, `….line.<n>`, `….caret` | text of a view, valued with its selected part up to 1024 characters; a line of it on the screen; the caret in it |
| `view.terminal.screen`, `….link.<n>` | the terminal in front, valued with the text on its screen; a place in a file or a web address in it |
| `view.terminal.tab.<id>`, `….tab.<id>.close` | tab of a terminal and its close button |
| `view.terminal.message`, `….retry` | why the shell does not run, and the button that starts it again |
| `view.<view>.place.<n>.<k>` | button on the `k`th place that line `n` of a text names: those in files, then web addresses |
| `view.<view>.find.<part>` | search bar of a text, with the parts of `doc.find` but for replacing |
| `source.choices`, `.row.<n>`, `.text`, `.empty` | list at the caret, a row in it valued with the type of the name, the documentation of the selected row, and what is said instead of rows |
| `view.<view>.header`, `view.<view>.text` | line above a text that does not scroll; formatted text, valued with its first 4000 characters as Markdown |
| `view.<view>.report` | text of a tool about the chosen row, valued with the text |
| `view.<view>.text.<part>` | such a text beside a tree, with the parts of a view of lines, such as `.line.<n>` |
| `doc.tab.<kind>:<resource>`, `….close`, `….unpin` | document tab, valued with the project and folders that tell apart tabs of the same name (its tooltip is `….tooltip`), and the button that closes it or, on a pinned one, lets it go |
| `doc.tabs`, `….<kind>:<resource>` | button that lists the tabs of the group, and a tab in that list |
| `tabs.used.<n>` | row of the list that appears while the user goes through the document tabs, the one used last first |
| `doc.group`, `doc2.group`, `doc.divider` | first and second editor group, selected while it has the focus; the divider between them, recorded when a drag resizes them |
| `doc2.…` | every `doc.…` id of a document's controls, in the second editor group |
| `doc.filter`, `doc.summary`, `doc.row.<n>` | active document's filter field, summary, rows |
| `doc.empty`, `view.<view>.empty` | present while no document is open; placeholder text |
| `doc.start.<item>`, `….<choice>` | command to begin with while no document is open, valued with its shortcut; a project used before, valued with its whole path |
| `status.message` | status bar message with paths shortened to their last part; absent once its time is over |
| `status.<item>`, `….severity`, `….progress`, `….spinner` | status label (`workspace`, `git`, `problems`, `problem`, `cargo`, `analysis`, `errors`) with what it says in words, also when the bar draws icons; `error` or `warning` icon, bar with its percentage, spinner |
| `status.modules` | how many modules could not be loaded; absent when all were |
| `status.position`, `status.indentation`, `status.language`, `status.read-only` | caret and selection, indentation and language of the text the user works on; present for a text that cannot be edited |
| `status.line-breaks` | `CRLF` while the lines of that text end so; opens the menu to change it |
| `doc.position`, `doc.save-state` | place, language and indentation, and full save state of an editor; recorded for tests, not drawn |
| `doc.notice`, `doc.notice.severity` | line below an editor that says why its file could not be saved, how it changed on disk or what it is |
| `doc.refusal`, `doc.refusal.button.<action>` | why a file cannot be shown, in place of its text, and the button that may help |
| `<id>.tooltip` | the open tooltip of `status.message`, a status label, a notice, an Output line or a row of a tree; present only while it is drawn |

The headless restart test also uses the real filesystem writer. It explicitly
permits external I/O wakeups in GPUI's test scheduler and completes the first
instance's shutdown before starting another against that state directory.
Persistence submission/coalescing/deadline tests use a controllable writer;
they are contract tests, not UI interaction or performance measurements.
The native `session-restore-across-restart` scenario exercises the production
worker wakeup and quit paths.
A headless flood test fills the completion queue, operates pointer and
keyboard controls while work remains, and then checks that all work drains.
Headless frames explicitly deliver GPUI next-frame callbacks. Key presses
include release events, so GPUI's keyboard-to-click handling is exercised.
The headless `native-plugin-view` scenario tests counter focus, Enter and
Space; observation tests reject missing and duplicate declared controls.

## Language servers in UI tests

The headless suite opens a file whose language server program does not exist,
reads the failure from the Language Servers view and restarts it from the
Tools menu with the pointer.

The headless `editor-groups` scenario uses real rust-analyzer and the
`groups` fixture opened through the folder chooser. It opens both files from
Files, splits right from a tab's context menu and clicks a tab of the other
group. It checks that typing, Go to Line, Find, the Files selection and
diagnostics belong to the group with the focus, and that a problem opens in
that group at its place while the other group's caret stays. It shows the
unsaved notes file in both groups, types in one view and undoes and redoes
the word in one step from the other, saves, closes one view and keeps editing
and undoing in the other, and checks that the other view's caret and
scrolling did not move. It covers each view with another tab and brings it
back, and opens the file in the other group while its tab there is covered,
checking that every view keeps its caret and scrolling. It drags the divider,
uses Grow, Shrink and Focus Other Group from the Window menu, and closes and
splits the groups with every shortcut, menu item and tab context menu item,
ending with Reset Layout.

The native `rust-analyzer-diagnostics-and-navigation` scenario runs
`scenarios::diagnose_and_navigate_rust` with real rust-analyzer and XTEST
input on the workspace fixture. It types `mod missing;`, waits for the error
in the editor's `doc.diagnostics` element and in Problems, and clicks the
problem to move the cursor to it. It moves the cursor onto
`greeter::greeting` with the arrow keys, presses F12 and expects the greeter
package's `lib.rs` at line 1, column 8. From there Go > Find References lists
the call on its new, unsaved line in `main.rs`, and clicking it opens that
place; Shift+F12 in `main.rs` lists the call and the declaration, and
clicking each opens its place. Go > Go to Definition, Ctrl+Shift+O and
Go > Document Symbols are used too; a symbol whose file is then edited is
refused. Waits for rust-analyzer ask again while it answers with less than
expected, for up to three minutes. Checkpoints keep a screenshot, the
semantic snapshot and the trace at each step.

## Projects in UI tests

Each native scenario runs in its own evidence directory, and the first
application instance there gets `fixtures/projects/` copied to `fixtures/`.
Most scenarios open a project by choosing `fixtures/<name>` in the system
folder picker; `debug-rust` and `editable-git-change-review` start from a
saved session with their project open. Cargo runs offline, and the runner
removes variables that would leak the test environment into it (`RUSTFLAGS`,
`CARGO_TARGET_DIR`, `LLVM_PROFILE_FILE` and similar). Steps that wait for
Cargo may take up to ten minutes; all other waits keep the driver's patience.
The fixtures depend only on paths inside them; tests never open a project
outside them.

A headless test answers Save As's question about an existing file with GPUI's
simulated save dialog: after `Ctrl+Shift+S`, Escape, Enter and the Cancel
button leave both files unchanged on disk, and the Replace button writes the
edited source to the target.
Platform and editor tests cover metadata preservation, atomic replacement, every
refusal and each kind of change between inspection and writing.

## Workbench and editor UI tests

The headless `dock-layout-controls` scenario drags each dock's divider with
the pointer, past both limits, hides, shows and resets the docks with View
menu items and with Ctrl+B, Ctrl+J and Ctrl+0, turns the mouse wheel over a
tab row to reach the last tab of each dock at its limits, and reads every
size from the `dock.left` and `dock.bottom` bounds in the semantic snapshot.

The headless restart test
`session_is_restored_into_the_window_after_a_restart` resizes every dock,
puts Problems on the right, brings the Projects view forward and hides
Outline and then the left dock. It also shows a log below the other and grows
the lower group. After the restart it checks that the right dock, the sizes,
the hidden panes, the front views and the editor groups came back. The
platform's `layout` tests cover limits, commands, views on the right, saving, a
layout saved with two docks and the fallback for an outdated or damaged
layout.

The native `rust-analyzer-diagnostics-and-navigation` scenario goes through listed
references while the keyboard stays in the list, follows one after an edit above
it, and returns from a definition and from the list with `Alt+Left` and
`Alt+Right`. A headless test covers a tree that follows the caret.

The Rust plugin's unit tests check where the files of modules are found and
which conditions a build meets, and an integration test follows the rows of
Projects through unsaved edits and build configurations. `installed-application`
browses nested modules in the installed release build.

The native `session-restore-across-restart` scenario starts the demo three
times over one state directory. The first instance opens a Cargo project and
two plain projects with Ctrl+O and the system picker, opens three files from
the Projects tree, moves the cursor of two tabs with the keyboard, writes a
comment on a line, selects a target and exits through File > Exit. The runner
then deletes one project folder and one open file. The second instance must
show the remaining tabs in the same order with the same active tab and cursors,
the comment at its line, the selected target in the active project, and Output
lines naming the skipped project and file; it closes a project and reopens it
through File > Recent Projects, then chooses the deleted project there and
checks that it is removed. The third instance starts with `--no-restore`, must
show no tabs and no project, and reopens a project from Recent Projects. Each
instance's state file is kept, and the project configuration files must be
unchanged at the end. The gate's scenario declares the checkpoints
`before-exit`, `restored`, `restored-comment`, `recent-projects`, `empty-start`
and `recent-project-in-empty-start`, each of which must have its screenshot,
snapshot and trace. While the scenario is under review, the gate exports them
with each instance's state file and exit report as
`session-restore-across-restart-*` files.
Checkpoints of a restarted instance carry its name first, such as
`second-01-restored.png`.

Every other native scenario starts with its own new state directory, so no
scenario restores the session of another.

The headless test
`line_commands_and_bracket_matching_work_by_keyboard_and_pointer` opens a Rust
source, replaces its text with four lines and operates every line command
from the Edit menu with the pointer and from its shortcut: Indent, Toggle
Comment (the indentation must stay) and Outdent on one line, Move Line Down
and Up (and the refusal on the last line), Toggle Comment on three selected
lines undone by one Ctrl+Z, Duplicate Line, and Delete Line on one line and
on two selected lines undone by one Ctrl+Z. Each step reads the cursor line
and its number, and Select All reads the whole text after the moves, the
comment of the selected lines and its undo, and the duplicates and deletes.
It then types a Rust function, checking the closing bracket and quote,
stepping over them, the indentation Enter keeps, an unpaired lifetime quote
and a bracket inside a character literal, and reads the `doc.brackets`
element while moving the cursor over brackets. Another headless test runs
Indent and Outdent on a selection that ends at the start of a line, forward
and reversed, and checks that the next line is untouched.

A headless test drives a test module's tree and list menus by pointer, the
Menu key and Shift+F10, without Cargo or rust-analyzer: a right-click acts on
the node or row under the pointer, a disabled item shows its reason, and
Escape runs nothing. `complete_from_the_editor_context_menu_uses_the_caret_list`
asks rust-analyzer for completion from the editor's context menu. To aim at a
text place it reads the `doc.caret` element there, moves the caret away and
right-clicks the recorded place.

The headless test `command_palette_runs_commands_by_keyboard_and_pointer`
opens a local `main.rs` and operates the palette with the keyboard and
pointer: `Ctrl+Shift+P`, View > Command Palette…, typing in the search field
and a click on it, `Up`, `Down`, `Enter`, `Escape`, clicks on rows and a
click outside. It checks the count of listed commands, that the palette
replaces an open context menu, the first match with its menu path and
shortcut, that commands run on the editor's selection and cursor, that a
refused entry runs nothing, and which part has the keyboard after each close.
Others check that every registered command of the demo is listed, and pin, hide
and give another shortcut to commands by keyboard and pointer.

The headless test `find_and_replace_search_the_source_by_keyboard_and_pointer`
opens a plain text file and operates Edit > Find and Replace and Go to Line by
menu and by Ctrl+F, Ctrl+H and Ctrl+G. It types text, steps through matches
with Enter, Shift+Enter and the previous and next buttons, toggles case,
whole word and regular expression and reads the match count, enters an
invalid expression and checks the document stays saved, runs Replace and
Replace All and reads the changed lines with Go to Line, undoes each with one
Ctrl+Z, and enters line numbers and columns outside the document. Escape and
the close buttons must return the keyboard to the editor. An editor test
checks that a read-only file offers search and Go to Line but not Replace,
and a platform test refuses a Replace All result over its size limit.

The headless test `back_and_forward_walk_the_history_by_keyboard_and_menu`
gives the two finder fixture projects readers of 60 lines and jumps between
them with Find File and Go to Line. It walks back and forward with
`Alt+Left`, `Alt+Right`, Go > Back and Go > Forward, checking the file, line
and column each time. The headless test `the_line_above_a_text_leads_around`
reads the folders, the file and the functions around the caret in the line
above a small file, goes to a neighbouring function with its list and to the
row of a folder in Files, hides the line in the View menu and reads the title
of the window. `a_discarded_change_comes_back_from_the_local_history` discards the
changes of a file in Git > Changes, opens the history of the file from its row in
Files, restores what it had and saves that.

## Evidence

`target/e2e/` after a native run:

- `report.json`: tier, input route, display, the GPU adapter the window
  reported, and every scenario with its outcome, duration and files;
- after a full gate, `worker-1/` through `worker-4/` contain the separate
  native runs. The merged report lists their displays, renderers, exit
  statuses and durations, and per-scenario paths at the top level link to
  the original evidence folders. Its duration measures elapsed wall time;
- per scenario: numbered screenshots, each with its matching element snapshot
  and event trace (`*.snapshot.json`, `*.trace.json`), application logs and
  exit reports;
- `xwayland.log` from the private X server.

A screenshot is accepted only when its pixels contain the painted binary marker
of the snapshot requested immediately before capture. A later repaint does not
invalidate that matched image; waiting for two snapshots to agree can starve
capture while an input caret blinks. For the same reason an application served
for automation keeps the caret steady: a blinking caret renders a new frame twice
a second, and the display then trails the newest frame number by several frames
and never matches.
The marker includes an inverted row to reject incomplete/mixed markers.
The checkpoint trace ends at the captured frame's observation sequence.
Polling is bounded by a deadline; elapsed time alone never accepts an image.
Unmatched capture timeouts retain explicitly named raw pixels, before/after
snapshots and the trace for diagnosis; these are never accepted checkpoints.
This correlates the X-server image with semantic evidence, not physical
monitor presentation. Ordinary windows do not draw the automation marker.

The gate's last step, `retrowork-evidence`, requires every scenario of the
native suite to have passed, which includes its evidence check, and requires
the coverage summary. With `--into`, which the gate passes when
`KTASK_ARTIFACT_DIR` is set, it exports for review:

- `e2e-report.json` and `coverage-summary.txt`, always;
- the checkpoints, other named screenshots and records of each scenario under
  review, named after the scenario. A native scenario is under review when its
  module in `crates/testkit/src/scenarios/` changed since main: in commits
  after the branch left main, in uncommitted edits or as a new file.
  `scripts/check.sh` lists those files, as it does to choose the tests that
  run first, and passes them as `--changed`. Changes to the shared
  helper modules put no scenario under review. Evidence of other scenarios is
  still checked but stays in `target/e2e`. When no scenario module changed, or
  the gate cannot find where the branch left main, only the report and the
  summary are exported.

A file whose bytes equal a file already exported in the same run is not copied
again; the step prints which exported name stands for it, so a repeated final
screenshot or whole-run trace is stored once. The export may hold at most
`MAX_FILES` (120) files and `MAX_BYTES` (96 MiB). The supervisor archives at
most 256 files per check and 1 GiB per attempt, and an attempt can pass the
gate several times. Files already in the export directory that the export does
not overwrite count toward the budget and are left in place; a file with an
export name is replaced by a new file, so another name linked to it keeps its
bytes. The export
directory may hold only regular files: if it holds a directory, a symbolic link
or any other kind of entry, the step copies nothing and fails, naming the
entry. When the whole scenarios under review do not fit, the step prints the
file count, the total size, how much of it was already in the directory and
the five largest files, then exports only the last checkpoint each of them
declares, with its snapshot and trace, and names the scenarios it reduced.
Only when that is still over either limit does it copy nothing and fail; then
reduce screenshot size, and do not raise the budget.

The full gate runs the unit and integration tests for platform, editor, Projects,
assistant, suggestions, test writer, line tests, comments, local history, file
finder, Cargo, Ninja, language server, Rust, terminal, logs and log-stats
under coverage once, each test in a process of its own. Aggregate line coverage must reach 90% across those seventeen
packages and independently reach 90% across platform, Projects, Cargo, logs
and log-stats.
Stable rustdoc runs their doctests separately. The remaining workspace packages
run normally, including the headless UI suite.

Every native run checks each scenario's evidence as the scenario finishes:
a scenario whose steps passed fails when a checkpoint it declares was not
recorded, or a recorded checkpoint lacks its screenshot, snapshot or trace.
The gate runs the full native suite and, when packaging changed,
`installed-application` alone.

## Running

```sh
cargo test --workspace                               # all cargo tests, including headless GPUI
cargo run -p retrowork-testkit --bin retrowork-e2e                                # native suite
cargo run -p retrowork-testkit --bin retrowork-e2e -- --only debug-rust --artifacts target/e2e-debug
cargo run -p retrowork-testkit --bin retrowork-e2e -- --list --shard 2/4
cargo run -p retrowork-testkit --bin retrowork-e2e -- --list
cargo test -p retrowork-testkit --test headless filter_by_keyboard
RUST_GDB=/path/to/gdb cargo test -p retrowork-rust --test rust gdb_   # the debugger with another GDB
```

The gate runs the native suite in up to four concurrent workers. `scripts/check.sh`
starts a private Xvfb for each worker and passes its display in
`RETROWORK_E2E_DISPLAY`. Each worker runs `--shard INDEX/COUNT`, with indices
starting at one, and writes its own artifact directory. The gate waits for all
workers, merges their reports and records the native stage duration in
`target/check.log`. The scenarios that the change can break run in a first round, with
`--only` for each of them, and the others in a second one after the coverage step. The
merged report has both rounds. Packaging, when required, uses one of the displays after
the workers finish. The application renders with Mesa's software Vulkan driver. Run
directly, the native suite needs a Wayland session with Xwayland, or
`RETROWORK_E2E_DISPLAY` naming an X display with XTEST, plus a Vulkan driver.
To run shards directly, give each concurrent invocation its own `--artifacts`
directory and separate display.
Without them it exits with status 2 and says what is missing; the gate fails.
Exit status 1 means a scenario failed.

Every test kit binary links the whole application. `.cargo/config.toml`
builds them without debug information, so each is a few megabytes instead of
about a gigabyte and a test build links them in seconds within the gate
host's memory. Panic messages still name the file and line; backtraces show
function names only.

## Adding a UI test

1. Give every new control a stable id through the workbench's semantic
   registration (contributed menus, toolbar items, tabs and shortcuts get one
   automatically).
2. Add steps to a scenario, or a new scenario module, using only `Ui`
   operations. Assert on what the user would see: element text, selection,
   focus, Output lines, and the trace for cause and order. A new module named
   after its scenario holds `SCENARIO`, a `HeadlessScenario` or a
   `NativeScenario`, and the steps only it uses. Its `crates` are the packages it
   uses, so that a change to one of them runs it. A new module of the headless suite
   needs an entry in `HEADLESS_TESTS` for that. A step that uses an element or a command
   of a package that is not named there fails. What the ids of a new plugin begin with
   belongs in `PROVIDED` in the registry.
3. Declare the module in `crates/testkit/src/scenarios.rs` and add its name to
   the `headless` list of `scenario_modules!`, or to the `native` list only
   when it is the one scenario of an everyday Rust workflow. The headless test
   or the native run, and its required evidence, follow from that.
4. Run `cargo test --workspace` and `cargo run -p retrowork-testkit --bin retrowork-e2e`; look at the screenshots.

## System folder picker

Production folder selection uses GPUI's platform API and the user's desktop portal.
Headless tests inspect the GPUI prompt options and simulate cancellation; they
do not claim to exercise an OS dialog. Native tests start the installed D-Bus,
xdg-desktop-portal and GTK portal backend on the private test display. XTEST types
paths into the real system chooser and confirms or cancels it. Before
confirming, the capture must show the location entry focused and holding text;
a busy portal can drop the typed keys, and confirming an empty entry would
choose the folder on screen, the home folder, so the keys are sent again
instead. When the chosen Save As name already holds a file, the GTK chooser
asks whether to replace it. The driver clicks away its completion list, clicks
Save, captures that prompt as `system-picker-<n>-replace.png` and clicks its
Replace button; the workbench's own question follows. No chooser UI or
portal response is implemented by RetroWork. Missing portal prerequisites fail the
gate. The test bus and services are stopped with the test server.

System-picker PNGs capture the chooser's X drawable. They are external-window
evidence, not workbench frame-marker snapshots. Project and editor checkpoints
still require frame-matched workbench screenshots, state and trace. Native tests
wait for the picker to close and its asynchronous result to reach the application
before issuing another command. Headless tests that wait for real worker
threads, such as filesystem-backed opens, call `allow_parking` so that GPUI's
deterministic test scheduler accepts their wakes.
