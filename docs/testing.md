# Testing

Performance testing is suspended until exclusive host access is available. `bash scripts/check.sh` runs all other gates; `cargo run --release -p retrowork-testkit --bin retrowork-perf` remains available for explicitly requested exclusive-host runs with unchanged budgets.

## Tiers

Each tier says exactly what reaches the application. Do not describe one as
another.

| Tier | Where | Input enters at | What it proves |
|---|---|---|---|
| Unit and contract tests | `crates/platform`, `plugins/*` | function calls | Module resolution, activation, commands, persistence, packages, parsing, filtering, statistics. |
| Process-plugin tests | `crates/platform/tests/process_plugin.rs` | real child processes | Deadlines, overload, floods, crashes, shutdown cleanup against misbehaving shell-script plugins. |
| Task-runner tests | `crates/platform/tests/task.rs` | real child processes | Streaming, line limits, backpressure, process-group cancellation, `SIGKILL` escalation also after the leader exited, leftover descendants killed at task end, drop after the leader exited, capture size limits, one deadline when a child or a detached process holds the pipes, and merged standard output and error keeping their write order. |
| Projects contract tests | `plugins/projects/tests/projects.rs` | platform API, shell-script provider | Opening, failures, scope, task states, bounded output, diagnostics to source lines, cancellation; build and run configurations: selectors, local state across restart, every dialog edit, comments kept in the shared file, refused deletions, hand-edited errors keeping the last valid set, a failed second write leaving both files and what is in effect unchanged. |
| Cargo tests | `plugins/cargo/tests/cargo.rs` | platform API, real `cargo` | Discovery, build, run, test and diagnostics on copies of `fixtures/projects`, offline; build and run configurations reaching the commands (profile, features, target triple, Cargo arguments, pinned build configuration, arguments, working directory, machine-local environment), manifests left unchanged, hand-edited configurations refused with their name and reason, Cargo arguments that override settings refused, a test started in its run configuration's working directory, Test Results with output and failure places, reruns that keep the package and run only the failure's target, reruns that replace the run's filters, a same-named test rerun in its own target and an ambiguous selection refused, and a stopped test run. |
| Ninja tests | `plugins/ninja/tests/ninja.rs` | platform API, real `ninja` and C compiler | Discovery, shared actions, custom Clean, missing targets and invalid options. |
| Language server tests | `plugins/language-server/tests/language_server.rs` | platform API, scripted fake server | Start-up parameters, document versions, Save As, close, requests, cancellation, outdated and restarted answers, crashes, start failures, a server that stops reading, shutdown; diagnostics with UTF-16 columns, stale, foreign, unversioned and excess diagnostics, and diagnostics after restart and Save As; definitions in another project and in the open document, references, nested and flat symbols, outdated results, withdrawn and outdated searches, invalid answers and availability; a closed `.rs` file in another project, with a non-BMP character before the target, opens at the exact character column from a UTF-16 server and its listed result is refused after a same-length rewrite that keeps the modification time; version 1 diagnostics delivered after version 2 was sent reach neither the session nor Problems, and a server that offers pulls is asked for current ones; an empty answer replaces listed results. Unit tests in `navigation.rs` deliver a queued cursor move after an edit, a close and a rename, and expect a refusal without reopening the old file; they also deliver read results after the asking document was edited, renamed or closed and expect no rows and no opened target. `files.rs` supersedes a blocked job three times with a controlled reader and expects one look at a time, the old job stopped and only the newest delivered, and a cancelled job stops without a newer one. With that reader, `navigation.rs` holds the look at a linked definition while the UI runs another command, then expects the linked file's document at the exact column; it starts a symbols search while a references search waits on its first file, then expects the second file never read and only the symbols listed; and it edits and saves an open definition target while the worker is held, then expects the cursor not moved and the listed result refused, after an unchanged target was revealed at its exact document, line and column. `crates/testkit/src/evidence.rs` removes single checkpoint files, report entries and outcomes from a complete bundle and expects each to fail the evidence check. A definition reached through a symlink opens the linked file's document at the exact column, also when it is already open. |
| Rust tests | `plugins/rust/tests/rust.rs` | platform API, real `rust-analyzer` | Unsaved edits reach rust-analyzer before and after a restart; after shutdown it has been stopped and reaped. An unresolved module is reported as an error at its place; the definition of a function in another package opens there, its references and the document's symbols are listed. |
| Headless GPUI | `crates/testkit/tests/headless.rs` | GPUI test platform events | The real `Workbench` with real layout, hit testing, focus and key dispatch. Nothing is drawn to a screen. |
| Native E2E | `retrowork-e2e` (`cargo run -p retrowork-testkit --bin retrowork-e2e`) | X server events from XTEST | The demo executable in a real window on a private X server: platform input layer, rendering, process plugin, Cargo/Ninja projects, persistence across restart. |
| Injected E2E | `retrowork-e2e --input injected` | GPUI event dispatch inside the running app | Same scenarios without the X input layer. Diagnostic only; not part of the gate. |
| Performance | `retrowork-perf` (`cargo run --release -p retrowork-testkit --bin retrowork-perf`) | XTEST and direct calls | Release build against budgets; see [quality.md](quality.md). |

## Scenarios

The Cargo configuration workflow (`configure_cargo_and_inspect_tests`) runs
headless with the fixture already open and natively after opening it through
the system picker. It tests a package with Alt+F6, opens a failure's place
from Test Results, reruns failed tests from the Run menu after another
package was selected in Projects, opens the configurations dialog with
Alt+Shift+F10 and adds a feature to Release, makes Release active from the
Run menu, tests with the toolbar, reruns one selected test with Shift+F6,
creates a run configuration with arguments, a machine-local variable and a
pinned build configuration, runs it with F6 and checks what the program
received, renames, duplicates and deletes run configurations, switches run
configurations from the Run menu and both toolbar selectors, and stops a test run that never finishes. Headless
controls drop keyboard and pointer input; the native
`dropped-pointer-configuring-cargo` control drops pointer input. All must fail.

The native `configurations-dialog-controls` scenario operates every kind of
dialog item: new build configurations by double-click and by a typed name,
rename, duplicate, delete, Use, profile choice, both feature flags, a
refused and an accepted target triple, Cargo arguments, environment, a run
configuration's target, shared and machine working directories, environment
and pinned build configuration, a machine-local build variable that reaches the program and stays out of the shared file, the default run choice, the refused deletion
of a pinned and of the last build configuration, and Escape to close. Its
`dropped-keyboard-configuring-builds` control drops keyboard input. The native
`rust-analysis-follows-build-configuration` scenario keeps an unsaved edit
while switching build configurations by menu and toolbar and checks that
rust-analyzer restarts only when its settings change; its
`dropped-pointer-reconfiguring-rust` control drops pointer input.

The source-editing workflow types into the actual editor, rejects dirty tab
closure and Exit, saves through Ctrl+S and File → Save, checks undo/redo across
Save, then closes and reopens the file to verify its disk contents. Headless
interaction tests also cover initially empty documents. The `doc.save-state`
probe exposes Saved, Modified, Saving and save errors alongside screenshots.
Filesystem tests use the installed `setfacl` command to verify preservation of
access ACLs and removal of unwanted inherited ACLs during replacement.

Discard confirmation uses the component library's actual modal and buttons.
Headless interaction tests cover Escape, pointer cancellation, blocked input
behind the modal, explicit discard and cancelling a multi-document quit.
The native editing workflow cancels close/quit, then discards through the
button and reopens the file to verify that disk contents were unchanged.
Contract tests reject consent for newer revisions, saves in progress and
already closed documents. Modal checkpoints paint the existing automation
frame marker above the backdrop so its shading cannot hide the evidence.

Save As tests cover no-clobber publication, unchanged originals, deferred
session completion, edits arriving during a save, resource reservations,
failed/stale results and persisted destination changes. The headless picker
test validates cancellation and document-bound responses using GPUI's test
platform; it does not claim to operate an OS dialog. The native editing
workflow uses XTEST in the actual system Save As dialog, verifies the new tab
name and undo/redo, saves again, then reopens the unchanged original.

Save All tests cover multiple projects, inactive source tabs, concurrent Save As,
independent disk-conflict failures, and retrying a captured document while another
tab is active. Headless controls exercise both its shortcut and menu item; the
native editing workflow edits two files, saves them together and reopens both
from disk. Write errors must retain edits and identify the file in Output.

Reload tests reject stale consent, newer edits during reads, concurrent writes,
changed file targets and read-only replacements. Integration tests cover missing
files, retry and saving against the reloaded baseline. Headless UI tests operate
the menu and discard controls while the fixture changes on disk. The native
editing workflow cancels and confirms Reload from Disk and checks that Undo
cannot restore the discarded buffer.

External-change tests cover the watch registry (modification, deletion, atomic
replacement, unrelated files, directory sharing and release on drop), the
session rules (clean refresh, retained edits with a visible conflict, deletion,
own-save echo and stale observations) and the Projects plugin through real
files. A headless test shows the conflict state in the editor while the buffer
keeps its text. The native `external-changes-to-open-source` scenario edits,
replaces and deletes the open file from outside the application while XTEST input
drives the editor, menu and discard dialog. Its native negative control drops pointer input while opening the source.
The project-opening scenario separately checks dropped keyboard input.

Rust highlighting tests check that the editor module names the language of
`.rs` files and drops it after Save As to a `.txt` name, that the bundled
grammar colours keywords, strings and comments around a syntax error without
splitting multi-byte characters, and that closing a document releases its
editor while a background parse is pending. A headless test types incomplete
code and Unicode into a file too large for a synchronous parse; GPUI's test
clock never lets the background parse finish, so the typed text appearing shows
input does not wait for it. The native `rust-syntax-highlighting` scenario
reads the painted pixels of the editor in frames matched to their snapshots: it
requires the theme's keyword and string colours on `main.rs`, the string colour
to vanish and return as XTEST typing replaces the code with an unfinished call,
and both colours to vanish after Save As to plain text. Its negative control
drops typed text and must fail.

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
the dialog's Restore and Discard buttons and Escape, check that shortcuts
behind the modal do nothing, and require dropped, misaimed and keyboard
faults to fail. The native `recovery-after-forced-termination` workflow ends
the demo with `SIGKILL` four times: it discards, restores with the button
and saves, restores a file changed meanwhile with Escape and checks that Save
refuses, edits and crashes again and checks that the restored conflict still
refuses Save, and then sets a damaged recovery file aside. Two native negative
controls drop the pointer and the keyboard while restoring and must fail.

Refused-draft tests use files whose path became a symlink to another file with
the same text, including a target whose name is not valid UTF-8. Projects tests check that the other file stays clean and unsaved,
that an occupied destination keeps the draft through a restart, and that a
fresh destination receives the exact draft and retires it. Headless tests
operate the dialog's save button and the picker (cancel, occupied path, fresh
path), Close and Escape, and require dropped and misaimed pointers to fail.
The native workflow repeats this through the system dialog after the fifth
termination.

The File Finder plugin has unit tests for traversal, ignore rules, bounds and the
worker, and integration tests through the platform with real projects and real
filesystem notifications (duplicate names, generated policy, create/rename/delete,
ignore changes, project closure, stale and vanished files). A headless GPUI test
runs the whole Find File workflow with pointer, keyboard and menu input, and
requires dropped keyboard and pointer input to fail. The native scenarios
`file-finder-search-and-open` and `file-finder-live-changes` in `retrowork-e2e`
repeat it through XTEST with files changed by another program, and three negative
controls drop keyboard and pointer input. Their evidence is in `target/e2e`, and
the evidence step checks the first scenario's checkpoints. The module
is inside the line-coverage scope.

On a shared desktop, prefer an isolated Xvfb display through
`RETROWORK_E2E_DISPLAY`, with its cookie supplied through `XAUTHORITY`.
The earlier file-finder experiment exposed desktop modifier contamination in nested
Xwayland: injected `r` arrived as `super-r`, and screenshot/frame matching also
failed during desktop activity. This is environmental interference, not proof
of a matcher failure. Nested Xwayland keeps host modifiers after its window loses
the host's focus, so before each chord the native driver presses and releases
any Shift, Control, Alt or Super key the X server reports held, and fails if a
modifier stays held.
The isolated validation uses Xvfb with Mesa llvmpipe, selected through
`VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json` on this host.
These are real XTEST interactions and software-rendered UI checks, not GPU
performance measurements. Xvfb was unpacked from a signature-verified Fedora
package into `/tmp` for this run; it was not installed system-wide.

User workflows are written once in `crates/testkit/src/scenarios.rs` and run
by both the headless and the native driver. A scenario can only send raw
input (click a position, press a chord, type text) and observe the window
(element snapshot, trace). It cannot call commands or handlers, so it passes
only if input travels the real route. The native driver sends the motion and
button events of one click or double click together and then waits once for
the X server: GPUI counts a press towards a double click only when it handles
it within 400 ms of the previous one, so presses sent one round trip apart
could be split by a slow frame on a busy host and arrive as two single clicks.
A right-click is the motion, a button 3 press and its release sent the same
way.

Scenarios find controls by semantic id and click the centre of their visible
part. They wait for observable conditions with a deadline, never for a fixed
time. Ids:

| Id | Element |
|---|---|
| `menu.<menu>`, `menu.<menu>.<item>` | menu title, item of the open menu |
| `context.<context>`, `context.<context>.<item>` | open context menu (`editor`, `tab`, `tree.<view>`, `list.<view>`) and its item |
| `palette.query`, `palette.count`, `palette.empty` | command palette's search field (value is its text), count of matches and no-match hint |
| `palette.item.<entry>` | palette row: label is the menu path, value the shortcut; selected while highlighted |
| `doc.caret` | caret of the active source, where a right-click on that place aims |
| `toolbar.<item>` | toolbar button or selector; a button's value says what it would start, a selector's is its choice |
| `toolbar.<item>.tooltip`, `toolbar.<item>.unavailable` | shown tooltip; why the selected choice cannot run |
| `dock.<left\|left-lower\|bottom\|right>` | shown dock or left pane |
| `dock.<location>.tab.<view>` | docked view tab |
| `view.<view>.node.<node>` | tree node; value `expanded`, `collapsed` or `leaf` |
| `view.<view>.row.<n>` | table row; value is its cells joined by tabs |
| `view.<view>.stacked.<n>` | top cell of a row that stacks its cells in a narrow dock |
| `view.<view>.line.<n>`, `view.<view>.prop.<name>` | text line, property row |
| `doc.tab.<kind>:<resource>`, `….close` | document tab, valued with the folders that tell apart tabs of the same name, and its close button |
| `doc.group`, `doc2.group`, `doc.divider` | first and second editor group, selected while it has the focus; the divider between them, recorded when a drag resizes them |
| `doc2.…` | every `doc.…` id of a document's controls, in the second editor group |
| `doc.filter`, `doc.summary`, `doc.row.<n>` | active document's filter field, summary, rows |
| `doc.empty`, `view.<view>.empty` | placeholder text |
| `status.message`, `status.modules` | status bar message with paths shortened to their last part, module count |
| `status.<item>`, `….severity`, `….progress`, `….spinner` | status label (`workspace`, `git`, `cargo`, `analysis`, `check-now`, `enable-checks`), `error` or `warning` icon, bar with its percentage, spinner |
| `doc.position`, `doc.save-state`, `doc.save-state.severity` | editor status line, full save state, its `error` or `warning` icon |
| `<id>.tooltip` | the open tooltip of `status.message`, a status label, `doc.position` or an Output line; present only while it is drawn |

The headless restart test also uses the real filesystem writer. It explicitly
permits external I/O wakeups in GPUI's test scheduler and completes the first
instance's shutdown before starting another against that state directory.
Persistence submission/coalescing/deadline tests use a controllable writer;
they are contract tests, not UI interaction or performance measurements.
Native restart workflows exercise the production worker wakeup and quit paths.
A headless flood test fills the completion queue, operates pointer and
keyboard controls while work remains, and then checks that all work drains.
Headless frames explicitly deliver GPUI next-frame callbacks. Key presses
include release events, so GPUI's keyboard-to-click handling is exercised.
Both drivers test counter focus, Enter and Space; observation tests reject missing
and duplicate declared controls.

## Language servers in UI tests

The headless suite opens a file whose language server program does not exist,
reads the failure from the Language Servers view and restarts it from the
Tools menu with the pointer; the same steps with dropped pointer input must
fail. Another headless test checks that the restart item is disabled, with its
reason, until a server has started and that clicking it runs nothing. The
native `rust-analyzer-lifecycle` scenario opens the workspace fixture's
`main.rs`, waits up to a minute for rust-analyzer to be Ready with one
document, restarts it through the Tools menu with XTEST input and waits until
it is Ready again with the document reopened.

The `problem-details` scenario opens the `details-alpha` and `details-beta`
fixtures, whose `src/main.rs` files are the same, and builds the first with
real Cargo. It checks that Problems lists Cargo's and rust-analyzer's errors
before the notes, double-clicks Cargo's multiline error and reads its
project, code, span labels, note and rustc's text in Problem Details, opens
the note's place, reads the help and suggestion of the second error, and
scrolls Problem Details to rustc's explanation of E0308. It
then selects rust-analyzer's error in the second project with the arrow keys
and opens it with Enter, reads its project, code and explanation link, opens
its place, edits that file and rebuilds, and checks that the details, their
place and the selected row still belong to the second project. Its
`dropped-keyboard-opening-problem-details` control drops the Enter and
expects the details to stay closed. It runs natively with XTEST input and
headlessly with the same steps.

The `toolbar-build-and-run-targets` scenario opens the `toolbar-alpha` and
`toolbar-beta` fixtures, each with a `src/main.rs`, and checks that both tabs
name their folders. It selects the first project's binary, shows the second
project's file, reads Run's tooltip and clicks Run, and expects Cargo to run
the first binary while the second file stays open. It selects the second
project's library and reads the warning in the Run Configuration selector,
its tooltip and its menu and Run's disabled reason. It chooses Text Only and
Text Below Icons in View > Toolbar with the pointer, picks Release in the
Build Configuration menu with the arrow keys and builds with F11. In every
style each toolbar control must be shown in full, apart from the others and
above the docks, with Build and Run right after their selectors. After a
restart in a 760 px wide window the kept style and the tabs come back, and
all three styles are checked again. Its
`misaimed-pointer-running-from-toolbar` control moves the click on Run 28 px
left, into the Run Configuration selector, and expects no task to start. It
runs natively with XTEST input and headlessly with the same steps.

The `editor-groups` scenario runs natively with XTEST input and headlessly
with the same steps, real rust-analyzer and the `groups` fixture opened
through the folder chooser. It opens both files from Files, splits right from
a tab's context menu and clicks a tab of the other group. It checks that
typing, Go to Line, Find, the Files selection and diagnostics belong to the
group with the focus, and that a problem opens in that group at its place
while the other group's caret stays. It shows the unsaved notes file in both
groups, types in one view and undoes and redoes the word in one step from
the other, saves, closes one view and keeps editing and undoing in the other,
and checks that the other view's caret and scrolling did not move. It covers
each view with another tab and brings it back, and opens the file in the
other group while its tab there is covered, checking that every view keeps
its caret and scrolling. It drags
the divider, uses Grow, Shrink and Focus Other Group from the View menu, and
closes and splits the groups with every shortcut, menu item and tab context
menu item, ending with Reset Layout. Its `dropped-pointer-switching-group-tab`
control drops the click on the other group's tab and its
`misaimed-pointer-switching-group-tab` control lands it on the title of the
tab beside it; both must fail before the tab comes to the front.

`scenarios::diagnose_and_navigate_rust` runs with real rust-analyzer in both
drivers: natively as the `rust-analyzer-diagnostics-and-navigation` scenario
with XTEST input, and headlessly on a copy of the workspace fixture. It types
`mod missing;`, waits for the error in the editor's `doc.diagnostics` element
and in Problems, and clicks the problem to move the cursor to it. It moves the
cursor onto `greeter::greeting` with the arrow keys, presses F12 and expects
the greeter package's `lib.rs` at line 1, column 8. From there Go > Find
References lists the call in the unsaved `main.rs` as outdated, because the
greeter's server has not seen the edit, and clicking it is refused;
Shift+F12 in `main.rs` lists the current call and declaration, and clicking
each opens its place. Go > Go to Definition, Ctrl+Shift+O and Go > Document
Symbols are used too; a symbol whose file is then edited is refused. Waits
for rust-analyzer ask again while it answers with less than expected, for up
to a minute. Checkpoints keep a screenshot, the semantic snapshot and the
trace at each step. With dropped keyboard input the headless run must fail at
the cursor check after typing.

`scenarios::assist_rust` runs with real rust-analyzer in both drivers:
natively as the `rust-analyzer-assistance` scenario with XTEST input and
headlessly on a copy of the workspace fixture. It places the cursor with the
arrow keys and shows the documentation and the signature of `greeting` with
Ctrl+Alt+D, Ctrl+Shift+Space and the Code menu. After F12 opens the greeter
library it presses F2, types `salutation` into the Assistance view's input and
presses Enter, expects both open files renamed, and takes the rename back in
both with Code > Undo Language Edit. It lists the code actions for `main` with
Alt+Enter and from the menu, double-clicks Generate a documentation template
and undoes it with one Ctrl+Z. It then types half a name and checks that no
command ran and no result was shown. It opens the caret list with Ctrl+Space,
types and backspaces with the list open, then opens it from the Code menu.
It clicks `greeting`, types `(` at the insertion caret, and undoes both edits.
The dropped-keyboard control must fail at the first caret check on both drivers.

The `rust-completion-import` scenario adds two types to the dependency's
open buffer and verifies the file on disk is unchanged. It checks dismissal
by Escape and outside click, arrow selection, Tab, one-click acceptance of a
different row, caret placement and one undo per insertion and import. A dropped
pointer control must leave the source unchanged. In `rust-and-cargo-status`,
Enter accepts an unsaved-buffer suggestion while the other workspace's Cargo
check is held inside its compiler wrapper.

`rust-and-cargo-status` runs in a 900 by 780 window on both drivers with two
Git projects on different branches. With an analyzer failure and with a
compiler error it requires the editor position, workspace, branch, Cargo and
analysis labels to be drawn whole and apart. It checks the spinners of
discovery, builds and checks, that they stop when the work ends or fails,
error icons, and that scopes and Cargo progress lines are in the details.
Scenarios read details by resting the pointer on the item until its tooltip
appears; the headless driver advances its clock by the tooltip delay. A
dropped hover in the headless pass and a misaimed one natively must leave the
Cargo details unread.
`language-server-progress-and-project-health` checks the bar at 42% and that
it stops when analysis is ready; `external-changes-to-open-source` checks the
warning icon of a disk conflict, the error icon of the refused save, the
cursor position beside it, and a status message that names only the file,
with the full path in its tooltip. Save As refusals and File > Reload name
only the file in both status lines as well. Native checkpoints retain the
screenshots, semantic snapshots and event traces.

## Projects in UI tests

Project scenarios run only natively, because they need real processes and
time. Each application instance starts in its own evidence directory, with
`fixtures/projects/` copied to `fixtures/`; scenarios type `fixtures/workspace`
or `fixtures/broken` into the project field. Cargo runs offline, and the
runner removes variables that would leak the test environment into it
(`RUSTFLAGS`, `CARGO_TARGET_DIR`, `LLVM_PROFILE_FILE` and similar). Steps that
wait for Cargo may take up to three minutes; all other waits keep the
driver's patience. The fixtures have no dependencies; tests never open a
project outside them. The Ninja scenario opens `fixtures/ninja`, then uses
Build, Run, Test and the contributed Clean menu item through real input.

The Save As overwrite workflow (`save-as-overwrite`) runs natively only, since
it needs the system save dialog. It creates a file beside an open source, asks
Save As to put the edited source there by `Ctrl+Shift+S` and by File > Save As,
and answers the question with Escape, Enter and the Cancel button, reading both
files from disk each time. It then agrees with the Replace button and reads the
result, undoes, redoes and saves to the new path. It changes another target
while the question is open and requires the target to keep that change and the
status bar to say nothing was overwritten, and chooses a file open in another
tab, which is refused without a question. Its negative controls drop the
pointer, misaim it 40 px below the buttons, misdirect it 81 px left onto Cancel
(`misdirected-pointer-to-cancel`) and drop the keyboard; all must fail with a
message naming the question or the save state. A headless test answers the same
question with GPUI's simulated save dialog and repeats it with a dropped click.
Platform and editor tests cover metadata preservation, atomic replacement, every
refusal and each kind of change between inspection and writing.

## Negative controls

Both drivers run scenarios through `Sabotage`, which drops pointer input,
misaims it by 40 px, or drops keyboard input; each run must fail. The native
runner also drops keyboard input while opening a project. A fifth control
captures old counter pixels, changes the counter through actual
input, and requires the frame check to reject those old pixels before saving
a matching new screenshot. The rust-analyzer lifecycle scenario also runs
with dropped pointer input, and the diagnostics and navigation scenario with
dropped keyboard input. These native negative controls must all be
detected. The headless suite also replaces Log Statistics with a stand-in
whose handler does nothing or whose shortcut runs another command, and removes a package's
menu items; the affected scenarios must fail at the expected step.

The `dock-layout-controls` scenario runs headless and native. It drags each
dock's divider with the pointer, past both limits, hides, shows and resets
the docks with View menu items and with Ctrl+B, Ctrl+J and Ctrl+0, turns the mouse wheel over a tab row to reach the last tab of each dock at
its limits, and reads
every size from the `dock.left` and `dock.bottom` bounds in the semantic
snapshot. Dropped pointer input, pointer input 60 px off the divider and
dropped keyboard input must each fail `dock-layout-controls`.

The `side-panes` scenario, also headless and native, drags the divider above
Outline, switches the navigation tabs with Outline in view, and hides and shows
Outline alone. It puts Problems on the right from the View menu and Output from
the palette, and checks that each returns to its place among the bottom tabs.
It resets the layout with the right dock in use, and again when only the front
tabs differ, and expects the front tabs of a fresh launch. Dropped pointer input and input 40 px below the divider must
each fail it without changing the layout. The native
`persistence-across-restart` scenario resizes every dock, puts Problems on the
right, brings the Projects view forward and hides Outline and then the left
dock. It also shows a log below the other and grows the lower group. After
the restart it checks that the right pane, the sizes, the hidden panes, the
front views and the editor groups came back. The platform's `layout` tests cover limits,
commands, the right pane, saving, a layout saved with two docks and the fallback
for an outdated or damaged layout.

The native `rust-analyzer-diagnostics-and-navigation` scenario ends by putting
Navigation and then Problems in the right dock at its first width, where each
must show its location or message across the dock and open it. `rust-outline` adds
more symbols than Outline has room for below Projects and expects the caret's
symbol in view after each jump, and again after scrolling Outline away and
moving the caret off the symbol and back with Up and Down. Headless tests cover both renderers of a table
in a dock dragged narrow and wide, and a tree that follows a caret.

The native `open-folder` scenario finds no import choice in the File menu or the
palette, then uses Open Folder from the palette, the menu and `Ctrl+O`. It opens
a fresh plain folder and a fresh Ninja project and reads the configuration each
got, opens the first again after its file was edited, and opens a folder whose
configuration is invalid, reads the explanation, repairs the file and chooses
Retry Discovery. It also returns twice to an open plain folder whose
configuration became invalid and to an open Ninja project whose configuration
cannot be read: each time the project must come forward with its selection and
an explanation, until the file is repaired. Edited and invalid files and the Ninja manifest must stay as
they were. A dropped click on the menu item, and one that lands on the item
below, must each fail it. `open-cargo-checkout` covers a fresh, configured and
broken Cargo workspace, returns to an open one whose manifest is
unfinished and then to one whose configuration is invalid, and
checks that no configuration is written and that the broken manifests stay as
they were.

The `git-marks-while-typing` scenario runs native and as a headless test. It
types on marked lines in a comparison and in the ordinary editor, breaks,
inserts, deletes and undoes lines, saves, and switches tabs while a comparison
is pending. It reads the marks of every frame it observes. Each file may show
only the marks from before an edit, those the edit moved, and the refreshed
ones, in that order, so a mark that blinks fails it. The sequences are saved as
`*-frames.json` beside the screenshots. At the end the marks must match `git
diff`. Staging the file and taking it back then removes the marks for a moment,
which the same check must reject although the first and last frames are equal. A
dropped key must fail the scenario too.

The native `module-analysis-recovery` scenario starts a private link to the
application and moves it away, so no module worker can start. A narrow Projects
pane must show the whole explanation and the retry row. Files still opens a
source, and a typed error puts its badge on the crate beside the explanation.
A retry before the application is back explains the problem again. The
`module-recovery` fixture also nests a module turned off by configuration ten
levels deep, with child files of its own. While the worker is missing, its
module shows the explanation and retry row beside what it could read, still in
full view. After the application is back, one click on that retry row shows the
child modules, and reopening the library shows its modules. A dropped click on
the retry row must leave the explanation in place. A headless test covers the
explanation, the error badge, the nested failure and the dropped click, and the
Rust plugin's tests cover a worker that fails and a target that is reopened. `installed-application` browses nested
modules in the installed release build.

The native `follow-active-file` scenario opens two packages whose files have
the same names, each in its own Git repository. With closed module trees it
opens files by keyboard, one of them a module that the configuration turns off,
switches tabs quickly, follows a definition, goes Back and Forward and opens a
problem. It scrolls the file out of a low Files and Projects pane and returns
to each. It cancels and then applies the code action that creates a module,
applies one that creates nothing, and undoes a creation that changed on disk,
each after closing the library in the tree. Each time exactly one row may be
selected, in full view, or none for a clean file in Changes. It expects the
caret's symbol in Outline, the current file in Files and Changes when they are
chosen, typing to reach the editor without a click in it, and the run target to
stay. A dropped click on the other project's tab, and one that lands on the tab
of the same name beside it, must each fail it.

The native `session-restore-across-restart` scenario starts the demo three
times over one state directory. The first instance opens a Cargo project and
two plain projects with Ctrl+O and the system picker, opens three files from
the Projects tree, moves the cursor of two tabs with the keyboard, selects a
target and exits through File > Exit. The runner then deletes one project
folder and one open file. The second instance must show the remaining tabs in
the same order with the same active tab and cursors, the selected target in
the active project, and Output lines naming the skipped project and file; it
closes a project and reopens it through File > Recent Projects, then chooses
the deleted project there and checks that it is removed. The third instance
starts with `--no-restore`, must show no tabs and no project, and reopens a
project from Recent Projects. Each instance's state file is kept, and the
project configuration files must be unchanged at the end. The controls
`dropped-pointer-reopening-a-recent-project` and
`misaimed-pointer-reopening-a-recent-project` (24 px, one menu row) must fail
to reopen a recent project in a `--no-restore` start. The gate's
`retrowork-evidence` step requires the scenario to pass and the dropped-pointer
control to be detected, and checks the checkpoints `before-exit`, `restored`,
`recent-projects`, `empty-start` and `recent-project-in-empty-start`, each
with its screenshot, snapshot and trace, together with each instance's state
file and exit report and the control's `after` checkpoint, exported as
`session-restore-*` files while the scenario is under review. Checkpoints of a restarted instance carry its name
first, such as `second-01-restored.png`.

The native `line-editing-and-brackets` scenario opens a Rust source, replaces
its text with four lines and operates every line command from the Edit menu
with the pointer and from its shortcut: Indent, Toggle Comment (the indentation
must stay) and Outdent on one line, Move Line Down and Up (and the refusal on
the last line), Toggle Comment on three selected lines undone by one Ctrl+Z,
Duplicate Line, and Delete Line on one line and on two selected lines undone by
one Ctrl+Z. Each step reads the cursor line and its number; the checkpoints that read the whole text with Select All (after the moves, the selected-lines comment and its undo, and the duplicates and deletes) are the ones that would show an unintended edit elsewhere. It then
types a Rust function, checking the closing bracket and quote, stepping over
them, the indentation Enter keeps, an unpaired lifetime quote and a bracket
inside a character literal, and reads the `doc.brackets` element while moving
the cursor over brackets. It saves the document as a text file and checks that
Toggle Comment is disabled with its reason. The same workflow runs headless
against a Rust file, with further headless tests for a text file and for a
read-only source, and one that runs Indent and Outdent on a selection that ends at the
start of a line, forward and reversed, and checks that the next line is untouched. The three native negative controls
(`dropped-keyboard-editing-lines`, `dropped-pointer-editing-lines` and
`misaimed-pointer-in-the-edit-menu`, 24 px) must fail with a message naming the
Edit menu or the editor's state. The evidence step checks and exports the checkpoints
`indented-and-commented`, `lines-moved`, `lines-duplicated-and-deleted`,
`brackets-matched` and `comment-refused-without-token` as `line-editing-*`
files.

The native `context-menus` scenario opens the workspace fixture and operates
every context menu item with the pointer: Test, Build, Run, Open and Close
Project on Projects nodes, Rerun Failed Tests and Rerun Tests on a Test Results
node, Restart Language Server on a Language Servers row, and Cut, Copy, Paste
and every Go and Code command in the editor, each on a node, row or text place
other than the one selected before the right-click, and Show Documentation on
a word clicked inside a selection that ends on another word. It checks Cut and
Copy disabled after a right-click on unselected text. It opens menus with the
Menu key and Shift+F10 too, and closes one of the tree, one of a Language
Servers row and one of the editor with Escape, checking that no command ran. To aim at a text place it moves the
caret there with the keyboard, reads the `doc.caret` element, moves the caret
away and right-clicks the recorded place. Its negative controls
(`dropped-pointer-in-context-menus`, `dropped-keyboard-in-context-menus` and
`misaimed-pointer-in-context-menus`, 24 px) break input during the clipboard
steps and must fail with a message naming a context menu or the editor's
state. The evidence step checks and exports its checkpoints as
`context-menus-*` files. A headless test drives a test module's tree and list
menus the same way, without Cargo or rust-analyzer.

The native `command-palette` scenario opens the workspace's `main.rs` and
operates the palette with the keyboard and pointer: `Ctrl+Shift+P`,
View > Command Palette…, typing in the search field and a click on it, `Up`,
`Down`, `Enter`, `Escape`, clicks on rows and a click outside. It checks the
count of listed commands, that the palette replaces an open context menu, the
first match with its menu path and shortcut,
that commands run on the editor's selection and cursor, that a refused entry
runs nothing, and which part has the keyboard after each close. The native
negative control aims 32 px below a palette row and must fail with a message
naming the palette or the editor's selection. The evidence step checks and exports its checkpoints as
`command-palette-*` files. A headless test runs the same workflow on a local
file, another checks dropped keys, typing, clicks and misdirected clicks, and a third checks that the
demo's every registered command is listed.

The native `find-replace-and-go-to-line` scenario opens a source and operates
Edit > Find, Replace and Go to Line by menu and by Ctrl+F, Ctrl+H and Ctrl+G.
It types text, steps through matches with Enter, Shift+Enter and the previous
and next buttons, toggles case, whole word and regular expression and reads the
match count, enters an invalid expression and checks the document stays
saved, runs Replace and Replace All and reads the changed lines with Go to
Line, undoes each with one Ctrl+Z, and enters line numbers and columns outside
the document. Escape and the close buttons must return the keyboard to the
editor. The same workflow runs headless against a plain text file, and a second
headless test checks that a read-only file offers search and Go to Line but
not Replace; others cover a Replace All result over 4 MiB on both search
routes and the columns of lines with carriage returns. The three native
negative controls open the source and the find bar with working input, then
drop the keyboard, drop the pointer or aim it 40 px lower while the matches are
stepped through; each must fail with a message naming the bar or the editor's
state, not the setup. The evidence step
checks and exports its checkpoints `found-text`, `regular-expression-found`,
`invalid-expression-reported`, `replaced-all` and `go-to-line-refused` as
`find-replace-*` files.

The native `navigation-history` scenario gives the two finder fixture
projects readers of 60 lines and jumps between them with Find File and Go to
Line. It walks back and forward with `Alt+Left`, `Alt+Right`, Go > Back and
Go > Forward, checking the file, line and column each time, and sees each menu
item disabled with its reason where there is nowhere to go. It closes a tab and
returns to it, shortens a closed file so that a place in it lands at the end of
the text, and removes a closed file so that its places are skipped with a
message. The native negative control drops keyboard input during navigation and
must fail with a message naming the Go menu or the cursor position. The evidence step checks and exports
its checkpoints as `navigation-history-*` files. A headless test walks the
same history and another checks dropped keys, dropped clicks and clicks aimed 40 px too low. The
diagnostics and navigation scenario also returns from a definition and from a
listed result with `Alt+Left` and `Alt+Right`.

Every other native scenario starts with its own new state directory, so no
scenario restores the session of another.

## Control coverage

The native runner asks the application for every contributed control (menu
items, toolbar buttons, dock tabs, shortcuts) and counts those a passing
scenario operated, from `ui.activate` events. Controls operated just before
the application quits are read from its exit report. A control no scenario
operates fails the run. A new contributed control therefore needs a scenario
step with an assertion on what it visibly does.

## Evidence

`target/e2e/` after a native run:

- `report.json`: tier, input route, display, the GPU adapter the window
  reported, every scenario with its outcome, duration and files, the negative
  controls, and control coverage;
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

The gate's last step, `retrowork-evidence`, requires every scenario in
`SUBJECTS` (`crates/testkit/src/evidence.rs`) to have passed, the checkpoints
reviewers inspect to exist with their snapshot and trace, and its negative
control to have been detected; it also requires the coverage summary. With
`--into`, which the gate passes when `KTASK_ARTIFACT_DIR` is set, it exports
for review:

- `e2e-report.json` and `coverage-summary.txt`, always;
- the checkpoints, other named screenshots and records, and the negative
  control's `after` checkpoint of each scenario in `UNDER_REVIEW`, the short
  list of scenarios under review in the same file. Each change replaces that
  list with the scenarios it adds or alters. Evidence of other scenarios is
  still checked but stays in `target/e2e`. A change that adds or alters no
  scenario leaves the list empty, and only the report and the summary are
  exported.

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
entry. Over either limit
the step copies nothing, fails, and prints the file count, the total size, how
much of it was already in the directory, and the five largest files. Then shorten
the list of scenarios under review or reduce screenshot size; do not raise the
budget.

The full gate runs the unit and integration tests for platform, editor, Projects,
file finder, Cargo, Ninja, language server, Rust, logs and log-stats under
coverage once. Aggregate line coverage must reach 90% across those ten
packages and independently reach 90% across platform, Projects, Cargo, logs
and log-stats.
Stable rustdoc runs their doctests separately. The remaining workspace packages
run normally, including the headless UI suite.

A focused native run exercises the selected scenario and its native fault
controls and checks the scenario's checkpoints and every control's after
checkpoint. With `--skip-negative-controls`, it still checks the scenario's
checkpoints. The full gate runs focused checks for the native plugin view and
session restore, including a session restore run with fault controls disabled.
Each has a separate evidence directory. The headless suite covers additional dropped
and misdirected input variants for docks, navigation history and the palette.

## Running

```sh
cargo test --workspace                               # all cargo tests, including headless GPUI
cargo run -p retrowork-testkit --bin retrowork-e2e                                # native suite with negative controls
cargo run -p retrowork-testkit --bin retrowork-e2e -- --only command-palette --artifacts target/e2e-palette
cargo run -p retrowork-testkit --bin retrowork-e2e -- --list
cargo test -p retrowork-testkit --test headless filter_by_keyboard
```

The gate runs the native suite headless: `scripts/check.sh` starts Xvfb and
passes its display in `RETROWORK_E2E_DISPLAY`, unless that variable is already
set. The application then renders with Mesa's software Vulkan driver. Run
directly, the native suite needs a Wayland session with Xwayland, or
`RETROWORK_E2E_DISPLAY` naming an X display with XTEST, plus a Vulkan driver.
Without them it exits with status 2 and says what is missing; the gate fails.
Exit status 1 means a scenario failed, a negative control went undetected, or
a control was not exercised.

## Adding a UI test

1. Give every new control a stable id through the workbench's semantic
   registration (contributed menus, toolbar items, tabs and shortcuts get one
   automatically).
2. Add steps to a scenario, or a new `Scenario`, using only `Ui` operations.
   Assert on what the user would see: element text, selection, focus, Output
   lines, and the trace for cause and order.
3. Add the scenario to `scenario_tests!` in `tests/headless.rs`, unless it
   needs real processes or operating-system behavior.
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
before issuing another command. Filesystem-backed open workflows run in
the native suite; GPUI's deterministic headless scheduler does not accept wakes
from those real worker threads.
