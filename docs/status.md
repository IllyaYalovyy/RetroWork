# Status

RetroWork is a tested prototype foundation, not a finished IDE or a stable
community-plugin SDK. The reviewed foundation refactorings are implemented.
Performance runs are suspended until explicitly authorized with exclusive host
access.

## Local installation

The source installer builds and installs RetroWork on Linux under a chosen
prefix with a desktop launcher, icon, sample packages and license inventories
for the shipped executables. The workbench and its samples can run outside the
checkout. Help > About RetroWork and `--version` report version and build
information. Uninstall preserves settings and recovery data by default.
See [Install on Linux](../README.md#install-on-linux).

The application keeps a log of itself in its state folder, and Help > Show Log shows
its newest lines. When a part of it fails, it writes a report, and the next start
names that in Output. With `--no-state` there is neither. Nothing is sent anywhere.

The installer uses the host's graphics libraries and development tools.
Users can install declarative and process packages. Language adapters and
native workbench views still need to be compiled into the application.

## Rust MVP support

| Workflow | Supported behavior and limits |
|---|---|
| Open and edit | Use File > Open Folder to select a Cargo checkout. Open the target from Projects, follow a definition across crates, and return with Alt+Left. Request completion with Ctrl+Space, accept a prefix match with its import, and continue typing in the editor. Code Actions can extract a selection into a function. Multi-file rename offers a preview and can be undone from the Code menu. Analysis depends on the selected toolchain, configuration and rust-analyzer capabilities. |
| Build, run and test | Cargo builds and runs selected targets with named build and run configurations. The IDE saves changed source before a launch, list Cargo test results, and rerun a test. Results are read from the test harness's text output. Test Changes runs only the tests of the packages with changed files and of those built with them. Run at Cursor and Test at Cursor keep harness capture enabled, so test prints and panic diagnostics do not split parallel result lines. Test Results flags a mismatch when the recognized results differ from the harness summary, and Build Output keeps the harness text. Build scripts and macros execute through Cargo. Analysis of code that needs them requires explicit workspace consent. |
| Test coverage | Run > Test with Coverage instruments and tests the selected Cargo workspace, package or target. An active named run configuration supplies its target and settings. The Coverage dock shows the latest completed report with its scope, feature options, UTC completion time, line counts and per-file percentages. Select a file to open it with coverage marks. Next and Previous Uncovered Line go through the blocks of uncovered lines and wrap within the active source. Test Changes with Coverage measures only the packages that the changes can affect. The review then shows a red bar beside each uncovered change, counts the covered lines in its toolbar, and the same two commands go through the uncovered changes of all files. Find Changes That No Test Notices runs the tests without each change and marks those that all tests pass without. It covers changed Rust files, not new ones. Uninstrumented lines have no coverage mark. Marks follow their lines through edits. A changed line has none until another successful run, and the report shows an edited file as stale. Clear Coverage removes the report from the open project. Failed or stopped runs leave any last completed report in place. |
| Terminal | Run the login shell in the bottom dock, in the project or a selected folder, with the project's toolchain. Several terminals, colours, selection, copy and paste, 10,000 lines of history, and programs that fill the screen or use the mouse. Places in files and web addresses in the text open with a click. Run in Terminal, or Run with a run configuration that asks for it, builds a program and runs it there. Input methods that compose characters do not work there yet, and the text cannot be searched. |
| External terminal | Open a Linux terminal from the Project menu, palette or Projects tree. The shell starts in the selected directory or project root with the Cargo workspace's toolchain, and survives project and IDE closure. User settings override discovery. Launchers that delegate to a server can report only the handoff. |
| Check, Clippy, Clean and Build Documentation | The Run and Projects context menus and keyboard shortcuts launch the selected Cargo scope in the shared task runner with Stop and visible commands. Check and Clippy diagnostics open their source from Problems and Clippy includes lint names. Check, Clippy and Doc use Cargo's default members at the workspace root. A target Clean applies to the owning package across profiles. Doc builds HTML for libraries, binaries and examples without dependency docs. A successful Doc offers to open the first reported index through the desktop handler until the next task starts for that project. |
| Debug | Launch a local Cargo binary, example or single Rust test. Attach to a process under the current Linux user with GDB and detach without terminating it. One local session is supported at a time. Remote debugging is outside the MVP. |
| Search and Git | Find text in open projects, including open editor revisions. Review, stage, discard, commit or amend changes, switch, merge and rebase branches, fetch, fast-forward pull and push. Decide the conflicts of a merge, a rebase, a cherry-pick or a stash in the review, then continue or abort it. |
| Restore and recover | Restore projects, source tabs and saved breakpoint state after normal exit. Restore drafts durably recorded before interruption. Conflicting disk revisions require explicit resolution. Project Health reports bad manifests and missing tools and offers actions to retry discovery or restart analysis. |

Search covers open projects. Generated sources are excluded by default.
Click the problem counts in the status bar after a compiler error to open
Problems and jump to the reported source position. Problems shows the compiler's
full text beside the list.
A tool failure can leave Problems empty. Project Health shows the failure and
the Retry Check action. Cargo can execute build scripts and macros. Analysis
of code that needs them requires workspace consent.

The gate checks open and edit with analysis, build, run and test, debug,
search, Git review and commit, restore and settings with one native scenario
each, using real rust-analyzer, Cargo, GDB and Git and X11 XTEST input and
recording screenshots, semantic snapshots and event traces; see
[Testing](testing.md#scenarios).

Local tool versions recorded for this update are Rust 1.100.0, Cargo 1.100.0,
rust-analyzer 1.100.0, rustfmt 1.11.0-stable, GDB 18.1 and Git 2.56.1.
The native debugger exercises GDB's DAP adapter on Linux. CodeLLDB 1.12.1
is a configured stdio alternative. Other platforms and versions require
their own evidence. The [scope](scope-of-work.md#after-the-rust-mvp) lists
work beyond the MVP.

Coverage requires cargo-llvm-cov 0.9 and LLVM tools for the selected Rust
toolchain. Build Output shows installation commands for missing tools. The
report covers the exported, instrumented source lines. Feature-gated code
that was omitted from the build and files absent from the tool's export
have no measurements. Standard coverage uses Cargo's supported test
targets. Doctest coverage requires separate nightly tool support. Results
are kept in memory. The report does not notice edits that other programs make
to closed files, but the marks of such a file are right when it is opened.

## Current behavior

- Files, in front after a project is opened, shows the folders on disk, and
  Projects the packages, targets and modules. Names have the colour of their
  Git state and rows end with its letter, with a mark for errors and warnings,
  which folders show for what is in them. Deleted paths appear under the
  project root. With several projects a line at the left edge marks the active
  one. The icon of a file follows its extension, and generated sources have
  their own.
- A click on a file shows it in a tab that the next one takes over, and a
  double-click, an edit or Enter keeps the tab. A tree with the keyboard
  answers to the arrow keys, Enter, Space, Escape, and the keys in its context
  menu.
- Letters look for a row in every tree. Only the rows with these letters in their
  name are left, with the rows that lead to them. Files reads the folders that
  were never opened for that, up to 20,000 files and without those that Git
  ignores, and Projects the modules of closed targets. Dependencies are found
  only below a Dependencies row that is open.
- Files and folders can be created, renamed, moved into another folder and put
  into the trash of the desktop, their path copied and their folder opened,
  from the context menu or by key. The pointer can carry a row onto a folder,
  which asks first. Open documents follow what is renamed or moved, with
  unsaved text and undo, and so do the open rows below a folder, breakpoints,
  closed tabs and the places of Back and Forward. A name that
  cannot be used stays in its field, with the reason. A Rust module gets another
  name together with the code that refers to it and the folder of its child
  modules, also from its own row in Projects. Moved into another folder, it leaves
  the code as it is. The buttons beside the tabs of the left dock do what is needed
  most, such as finding the file of the editor (Alt+F1) or closing all
  folders.
- Git > Changes (Ctrl+Alt+G) lists the changed files of each open worktree
  with a check box that says what the next commit holds. It is one list; a
  partly staged file has a dash. The active project's branch or detached commit
  appears in the status bar.
- Git > Review Changes (Ctrl+Alt+E), the toolbar and a click in Changes
  open one review per worktree. It stacks all changed files in one scroll. The
  right side is the working file in the document's own editor, so typing,
  undo, save, highlighting, completion and navigation are those of the file.
  The changes follow each edit at once. The sides stay level, with room left
  beside added and removed lines, and one column shows both on request. That
  choice is kept for all reviews (`review.side-by-side`). The
  changed words of a line are marked, and unchanged lines are folded away and open
  on request. The row in their place names the function and the type around the next
  change. The marks beside the scrollbar show where changes are. An
  edit that three or more changes repeat, such as a new name, is shown once
  with their number. The rows for the others tell what they do. Code that only
  went to another place, also in another file, has colours of its own and a link
  to the other place, and what was edited on the way is marked. Packages come
  before those that are built with them, and tests and documents after the code.
  Changes that are only in the white space of a line can be left out
  (`review.ignore-white-space`).
- Each change has a check box that stages or unstages it, together with its
  hidden repetitions, and a button that undoes it. Keys do the same for the
  change at the caret or the selected lines. A file's header stages, opens,
  discards or collapses it. The review compares with the last commit, the index
  or any older commit, and comes back after a restart.
- A comparison with a branch shows everything since the two parted: commits,
  staged, saved and unsaved changes, all still editable. The check marks say
  what the user reviewed. They are kept for each branch by the text that was
  seen, so they outlast restarts, amended commits and rebases, and later edits
  are open again. Reviewed files collapse, and all that was reviewed can be
  hidden. Changes lists the files of such a comparison below the uncommitted
  ones, with check boxes for the same marks.
- The commits of a branch can be reviewed one after the other (Ctrl+Alt+N).
  Each shows what is left of its changes in the present files, which stay
  editable. The marks are those of the whole branch.
- Go > Show Uses in Review (Ctrl+F12) adds the callers of the function at the
  caret to a review, also those that call it through a trait of the project, or
  the mentions of a type, a field or the selected name. For the method of a
  trait it adds the implementations. Files without changes are listed for that
  after the one where the user asked, open for editing, and leave with the uses
  unless they were edited. The keys for the changes stop at each use.
- The review tells why it cannot show a file: binary or non-UTF-8 content, an
  external filter, a link or submodule, or a size beyond its limits. It names
  the old path of a staged rename.
- Lines of any source can have comments, with replies, that are kept outside
  the repository and shared by its worktrees. The editor tints the lines and
  has an icon beside them, and the Comments pane lists what was said on the
  file or in the repository. The review and Git > Changes tell for each file how
  many open comments it has.
  Comments follow edits, undo and moved lines, and go along when RetroWork
  renames or moves the file or a folder around it. They are found again by their
  text after other programs changed the file. Other programs can write them
  too. See [Comments on code](architecture.md#comments-on-code). They are not
  sent to a code host.
- The user can choose an assistant: Claude or the models of OpenAI, with the
  login that the programs `claude` and `codex` have, or a model on a server, which
  can be the user's own machine. Quick and thorough questions can go to different
  ones. Until then nothing is sent. No assistant gets hidden files such as `.env`,
  apart from those that the user lists in the settings. OpenAI's own interface is
  no such server for questions on a project: its current models use no tools there.
  See [The assistant](architecture.md#the-assistant).
- The assistant can answer in a comment, and comment on the changes in a review or
  on code that the user chooses: lines, a file, a module, a folder or the whole
  project. It reads the project for that and changes nothing. What a review of code
  is worth is told before only for Claude. Comments on critical mistakes are red and
  come first. A review of code goes on after a failure, but not after a restart.
  Its remarks stay.
- Suggestions (Ctrl+Alt+I) opens a pane that tells what the code at the caret
  lacks: the fields of a value with their types, documentation and usual values,
  the arms of a `match`, the items of an `impl`, and the fields that open files
  use although the struct does not define them. The same key adds one after the
  other. The pane is on screen only when the user opened it and never takes the
  keyboard. It knows Rust only, and has nothing to say in the rules of a macro.
- While a function is begun, the pane lists functions of the project that are much
  like it. Only a model can tell whether one of them does the same.
- With an assistant, the pane also proposes fields and values, tells whether the
  project or the standard library has a new function already, and tells what the
  user may have overlooked in a function that they changed and left. It sends these
  structs and functions unasked, but only while it is on screen. The user can also
  let the assistant comment on critical mistakes by itself, and then changed
  functions are sent with the pane closed too. A model can miss a mistake, and a
  remark can be wrong. On a machine without a fast graphics card, a local model
  needs minutes for a function. See
  [Suggestions while writing](architecture.md#suggestions-while-writing).
- Write Tests (Ctrl+Alt+W) has the assistant write tests for the function at the caret.
  They run before they are listed, on Linux only, where they cannot change the
  project or other files and have no network. The user puts single ones or all
  that pass into the test module of the file. It does not know what other tests
  cover, and a module that both a library and a program can have makes all tests
  of the package build. See
  [Tests that a model writes](architecture.md#tests-that-a-model-writes).
- Tests of This Line (Alt+Shift+F5) lists the tests that run the line at the caret or
  the selected lines. Each test runs by itself for that, once, when the user asks, for
  at most two minutes. Ignored tests, documentation tests and targets with a test
  harness of their own are left out. A test that needs others to run before it fails
  here, and the list says so. The results are kept in memory, for the last eight
  searches. It works for Cargo projects with cargo-llvm-cov, and not if the Cargo
  configuration sets another target than the build configuration does. See
  [Tests of a line](architecture.md#tests-of-a-line).
- The editable source gutter marks added, modified and deleted lines relative to
  the Git index, including unsaved edits, with a thin bar beside the text and
  along the scroll bar; deleted lines are a short mark between two lines. The
  marks stay in place while typing
  and move with their lines until the next refresh. A click on a bar opens the
  review at that change. Background refresh also
  picks up external staging, commits and checkouts. Binary and conflicted files and
  text over 1 MiB omit gutter marks. Status and the gutter report when a path
  requires an external clean filter. Files beneath collapsed sparse index
  directories omit gutter marks and show the reason.
  See the limits in [Architecture](architecture.md#git-status).
- Git > Blame (Ctrl+Alt+H) opens a pane on the right with the author, the
  date, the commit and the message for the line of the caret. It follows the
  caret and unsaved edits, and says when a line is not committed yet, a file is
  not tracked or a file is not in a worktree. A `.mailmap` gives the names.
- Git > History (Ctrl+Alt+Y) lists the commits of the branch, latest first, with
  their branches and tags, author and date. File History and Line History list
  those that changed a file, a folder or some lines, and follow a file to its
  older names but not a folder. Each shows 1,000 commits at first. The search
  goes through all of them. Beside the list are the message, the first 200
  changed files with the numbers of changed lines, and for a file up to 500 of
  these lines. Enter reviews a commit in the present files. The list follows
  commits, fetches and checkouts. It shows another branch on request. From a listed
  commit a branch can start, one of another branch can be cherry-picked, one of this
  branch reverted, and the last one undone. Of a merge, the changes that it brought
  in are taken over or back.

- The check boxes, buttons and context menu of Changes stage, unstage and
  discard whole files. Checking a file saves it first. Discard refuses files
  with unsaved edits, says when staged work is lost, too, and brings a deleted
  file back as it was staged. The check boxes answer at once and Git follows.
- The message field above the list takes several lines and creates or amends a
  commit from the checked files with native Git identity, hooks and signing.
  A commit asked for while Git still stages files waits for them, and is not
  made when one of them fails. Failures are visible in Output.
  The [Git architecture notes](architecture.md#git-writes) describe the limits.
- The Git menu and branch indicator target the active project's worktree.
  The list of branches opens at once, has those first that were left last, shows the
  last commit of each and leads to a new branch if there is none of the typed name.
  Merge Branch and Rebase Onto take a branch from this list, too. Fetch, Pull and
  Push use native Git, with cancellable execution and diagnostics in Git Output.
  The indicator and a bar above the changed files tell how many commits wait to be
  pushed or pulled. Push makes a remote branch for a new one, and asks before it
  replaces commits there, for example after a rebase. Pull offers a rebase when both
  sides have commits.
  Edits in the worktree are saved before Git changes files. Open clean buffers follow
  disk changes. Stash and Pop handle the latest stash of tracked changes.
  The indicator reports what waits for the user, such as a merge or a rebase.
  Native credentials need a helper, agent or askpass program.
  [Branch and remote limits](architecture.md#branches-and-remotes)
- Files that Git could not merge are a group of their own in Changes, with the
  conflicts and files that are left. The review opens at the first of them when a
  merge, a rebase or a stash stops there. It has buttons and keys that take
  either side, both or a combination, and every choice can be undone. A file can be
  marked as resolved, and not resolved again, until the merge ends. Continue,
  Skip and Abort are in the Git menu, and Continue and Abort also above the files.
  A rebase that waits shows its branch, and Commit and Amend are off, because only
  Continue keeps the author of the commit and leaves the one before alone.
  The headless test `a_merge_with_conflicts_is_finished_in_the_review` does this with
  mouse and keys.

- Debug > Start Debugging (Ctrl+F5) builds the selected Cargo binary or
  example with debug information after the same workspace save checks as
  Build, Run and Test. The executable comes from Cargo's artifact message and
  runs with the selected arguments, environment and working directory.
- Debug > Debug Test and the Test Results context menu use the selected
  result. Debug > Debug Test at Cursor (Ctrl+Shift+F5) uses rust-analyzer.
  Cargo reports the test executable, and an exact harness filter limits
  execution to that case. The actions cover standard unit and integration
  tests, including ignored tests. Documentation tests, custom harnesses and
  module-wide debugging are outside this workflow.
- Debug > Attach to Process filters the current user's processes by name or
  PID. Linux and GDB are required for attach. Debug > Detach and Shift+F2
  resume the process. The IDE reports ptrace denials and calls out missing
  source locations with guidance on rebuilding with debug information.
- The Rust debugger provides persisted source breakpoints, verification and
  a current execution line. The Debug button on the toolbar starts what Run
  would run. Continue, Pause, Step Over, Step Into, Step Out
  and Stop are available through the Debug menu and shortcuts
  according to the session state, and on the toolbar of the Debug profile,
  which comes into use while a session lasts. It has Variables and Watches
  beside the text, the call stack in the left dock and the console at the
  bottom. While stopped, Call Stack lists
  threads and call frames, opens available local source, and labels frames
  without source. Variables shows arguments and locals, each value in one line,
  with parts that load when it is opened. What is open stays open from stop to stop,
  a step changes the panes at once without emptying them first, and changed
  values have another colour. A value can be copied, watched and, when the
  adapter supports it, set (F2). Watches are editable, can index vectors and maps,
  compare with texts and variants and ask for a length, reevaluate per frame at
  each stop and are saved with the session of the IDE. The bounded Debug Console
  shows program output, evaluates expressions in the selected frame and changes
  values by assignments, which the other panes show at once. It stays in front
  when the session ends, and names the breakpoints without code when the program
  never stopped.
- With GDB, a line stops the program once each time the program comes to it, also
  when it has several places where a breakpoint stops. Steps stay out of the standard library, enter
  closures that it calls, and return from it to the project.
- Restart Debugging (Alt+F5) ends the session, builds the same target from
  the saved edits and starts it with the configuration it had. The Debug profile
  stays in use meanwhile, and Stop takes the restart back. Without a session it
  starts what was debugged last.
- Run to Cursor (F4) continues to the line of the caret. A panic stops the
  program in the topmost frame of the project, unless Debug > Stop at Panics
  (`rust.debug-stop-at-panics`) is off.
- A breakpoint can have a condition, leave out the first times, write a message
  instead of stopping the program, and be off (Shift+F9, or the menu of its mark).
  Debug > Breakpoints lists those of the open projects beside a form. All of this
  is kept over edits and restarts, and works when the adapter supports it. The end
  of a session clears the inspection data. The console keeps what the program wrote
  until the next session. GDB 18.1 drives the native
  `debug-rust` scenario. CodeLLDB
  1.12.1 is a configured stdio alternative for launches. On Linux a
  per-session supervisor reaps the adapter’s remaining descendants at
  teardown, including after a broken adapter input pipe.

- `cargo run` starts the project workbench. Cargo and Ninja are bundled;
  demonstrations require `--samples` and packages require an explicit directory.
  There is no Makefile or task-framework dependency.
- The platform supports transactional contributions, owned services with
  dependency-scoped access, typed registries, reverse-order resource disposal,
  command registrations with availability, and asynchronous persistence/tasks.
- Native views use typed Rust models/events, view-scoped listeners and focus,
  and declared observable controls. Missing or duplicate observations fail tests.
  Tree/table/text/property models remain available. Process plugins cannot add views.
- Unsaved source edits are kept in a bounded recovery file by a background
  writer. After an interrupted session the next start offers Restore or
  Discard; restored text returns to the same document, and text for files
  changed meanwhile is restored as a conflict that Save refuses. Each live
  instance owns its recovery file through an OS lock.
- Normal Exit waits for background cleanup, including private Cargo check
  artifacts, and gives session persistence up to ten minutes. Quitting
  again skips the wait and may leave the session or cleanup incomplete.
- Starting again brings back the last session: open projects, open source
  files in tab order, the active tab, each file's cursor, the active project
  and the item selected in each project's tree. Projects reopen in the
  background after the first frame. Projects and files that no longer exist
  or cannot be read are skipped and named in Output; restoring only opens
  projects and never creates or changes one. File > Recent Projects
  lists up to ten recently opened projects, reopens one, and removes an entry
  whose folder or configuration is gone. `--no-restore` starts with an empty
  window and keeps the recent projects. See [Session restore](#session-restore).
- While no document is open, its place lists what to begin with, with the
  shortcuts: Find File, Find in Projects, Go to Symbol, Review Changes, Open Folder,
  New Project, the command palette, the settings and the recent projects that are
  not open.
- Save As replaces an existing file after **Replace _name_?** is answered with
  its button; Cancel, Escape and Enter keep both files. Targets that cannot be
  replaced safely are refused with a reason, and a target that changed since
  the question was asked is not overwritten. See
  [Save As over an existing file](#save-as-over-an-existing-file).
- Projects, Files and Changes are tabs of the upper left pane, with Outline
  in a pane below them. View > Outline (Ctrl+Alt+U) hides or shows Outline
  alone. The right dock holds the Documentation and Blame panes, and is hidden
  while it has no tabs.
- Every tab of a dock can be dragged to another place: in front of another
  tab, into another dock, or to the edge of the documents where a hidden dock
  will appear. The menu of the tab and Window > Move Panel do the same for the
  panel in front of the dock used last. Window > Show on the Right moves any
  view to the right dock and back to its place. Any view can be closed and is
  found again in Window > Panel.
- A profile is an arrangement for one kind of work: the panels with their
  places, sizes and front tabs, and the groups of toolbar buttons. Editing,
  Debug, Git and Search are built in. The selector at the right end of the
  toolbar and View > Profile switch between them. Each keeps what is changed
  while it is in use, and Reset Layout restores how it was at first. Debug
  comes and goes with a debug session, unless another profile is chosen
  meanwhile. View > Profile > New Profile makes one from what is on screen;
  those can be renamed and deleted, and are kept as `workbench.profiles` in
  the user settings.
- The toolbar shows groups of buttons: Build and Run, Debugger, Review, Git and
  Search. View > Toolbar Buttons and the menu of the toolbar show and hide a
  group in the profile in use.
- The user makes groups of buttons with New Button Group there, and fills them
  with Add Button in the menu of the toolbar or Alt+T in the palette. Without a
  group on the toolbar the button goes into a new one called after the profile. A
  button has the icon of another button for the same command, or else its title.
  Dragging changes the order. The groups are kept as `workbench.toolbar-groups`
  in the user settings, where a button can also get an `icon`. A button whose
  plugin is missing is not shown but keeps its place.
- Document tabs can be dragged along their row, into the other editor group, or
  to the right or lower edge of the text, which opens a second group with that
  document. A group whose last tab leaves closes.
- Ctrl+Tab and Ctrl+Shift+Tab go through the document tabs of the group in the
  order of their use, with a list of them while Ctrl is held. Ctrl+Page Down
  and Ctrl+Page Up go to the neighbours, and with Shift they move the tab.
  Closing the tab in front brings the one used before to the front; a
  neighbour, if none was used since the start. The button behind the tabs and
  Window > Go to Tab list all tabs of the group. Pin Tab puts a tab before
  those that are not pinned; its button lets it go. Close Others and Close All
  leave pinned tabs open, and documents that have unsaved edits or work under
  way. The order of the tabs and which are pinned are saved with the session.
  Reopen Closed Tab (Ctrl+Alt+Shift+T) opens the last closed one with its
  caret. The last 100 are remembered until the program ends, except previews
  that gave way to another file.
- Split Right and Split Down, in the Window menu, a document tab's context menu
  and their shortcuts, divide the document area into two editor groups. Every
  way of opening a file, including Files, Find File and Problems, opens it in
  the group with the focus, and commands act there. A file shown in both
  groups has one text, save state and undo history; each view keeps its caret
  and scrolling. See [Editor groups](#editor-groups).
- Projects, Files and Changes always follow the active file: the view in front
  opens the branches above its row, selects it and scrolls to it. A view
  without a row for the file selects nothing. The highlight never changes the
  active project, the build scope or the worktree that Commit uses. Modules
  beyond a page limit of the module tree and files reached through symbolic
  links are not found in Projects.
- A table too narrow for its columns, such as Problems in the right dock, stacks
  the cells of each row: the message on top, the rest below, and all of them in
  the row's tooltip.
- The docks are resized by dragging the divider between a dock and the
  documents, and the left panes by the divider between them. Each stays
  between a least size and the smaller of a most size and 60% of the window
  (side docks 140–640 px wide, bottom 70–480 px high, a left pane at least 70
  px high). Window > Left Dock (Ctrl+B), Bottom Dock (Ctrl+J), Right Dock
  (Ctrl+Shift+B) and Reset Layout (Ctrl+0) hide, show and reset them; showing
  a view of a hidden dock shows the dock. Reset Layout also puts every tab
  back and brings the first one of each dock to the front, as in a fresh
  launch. Sizes, visibility, the place and order of the tabs, open and closed
  ones and the front view of each dock are saved in the state folder and come
  back after a restart. A layout saved without the two newer panes keeps its
  sizes. A saved layout of another version, or one that cannot be read, is
  replaced by the default layout with a message in Output and the status bar.
  The library's resizable panels do the resizing; see the decisions for why
  its dock module is not used. Tabs keep their width: a row of tabs that does
  not fit scrolls sideways with the mouse wheel, and a selected tab is
  scrolled into view.
- The bottom dock starts with Output, Problems, Test Results and Build Output.
  Other views get a tab when something shows them: Search, References with the
  uses of a name, Assistance with an answer of the language server.
  A tab closes with its ×
  or a middle click, Window > Panel and the ⋯ button after the tabs list every
  view, and the arrow at the end hides the dock. The last tab does not close;
  its × hides the dock.
- The status bar has the branch, with the Git menu; the number of errors and
  warnings, which opens Problems; the state of the last Cargo check, with a
  menu to check now, see the result and choose checks on save; and the Rust
  analysis, an icon while there is nothing to say. The active project is named
  only while several are open. In the middle a message stays for eight
  seconds, or for up to a minute while it says that something is under way;
  what failed is red and stays until the next message, and a click opens the
  view that tells more: mostly Output, or the output of the build or of Git.
  At the right are the line and column of the caret, which ask for a line to
  go to, the size of the selection, the indentation and the language. They
  follow the file the user works on, also inside a review.
- A line below an editor appears only when there is something to know about its
  file: that it could not be saved, that it changed on disk, or that it belongs
  to a dependency.
- Source editing is the Editor module (`plugins/editor`), separate from
  Projects. It owns source documents, Save, Save As, Save All, Reload from
  Disk, external-change detection and recovered-text restoration, and needs
  no other module. Projects keeps discovery, actions, Build Output and Problems
  and opens files through the editor's `open_source`.
- Bundled Rust plugins can add marks beside the line numbers of an editable
  source and receive pointer clicks with the line and document revision.
  Marks from several plugins share an indicator and are listed in its tooltip.
  The limit is 256 marks per document, including temporarily hidden marks
  on deleted lines. A sample bookmark toggles with a click when `--samples`
  is enabled. Marks follow edits, undo and reload during the open session.
  Closing the tab or exiting clears them.
- Edit > Find (Ctrl+F), Replace (Ctrl+H) and Go > Go to Line (Ctrl+G) work on
  the active source document, through a bar above its editor. Search covers
  case, whole word, regular expression and the selected lines alone, steps
  with Enter, Shift+Enter or the buttons, and counts and highlights matches.
  Up and Down bring back earlier searches. Find Next (F3) and Find Previous
  (Shift+F3) go on without the bar. Replace and Replace All change the text as
  the user's own edits, so the document becomes modified and Replace All is
  one undo step. Read-only sources offer search and Go to Line only. Escape
  closes the bar and returns focus to the editor. See [Find, Replace and Go to
  Line](#find-replace-and-go-to-line).
- Edit > Toggle Comment (Ctrl+/ or Ctrl+Shift+C), Indent (Alt+Shift+Right), Outdent
  (Alt+Shift+Left), Duplicate Line (Ctrl+Shift+Down), Move Line Up and Down
  (Alt+Shift+Up and Down), Delete Line (Ctrl+E), Join Lines (Ctrl+Shift+J) and
  Sort Lines change the cursor line or every selected line of an editable source as
  one undo step. All but the first are in Edit > Lines. Expand and Shrink Selection
  (Alt+Shift+. and Alt+Shift+,) follow the grammar of the language. In Rust the
  editor closes brackets and double quotes, keeps indentation on Enter and marks
  the bracket matching the one at the cursor. Ctrl with the arrow keys, Backspace
  and Delete goes by the names in code, Home goes to the first letter of a line,
  Cut and Copy without a selection take the whole line, a bracket typed over a
  selection surrounds it, and Enter goes on with a comment. See
  [Line editing and bracket matching](#line-editing-and-bracket-matching).
- Ctrl+Shift+P and View > Command Palette… open a palette of every registered
  command with its place and shortcut, filtered by fuzzy matching. Enter
  or a click runs the entry in the context that was active before; commands
  that cannot run are shown with their reason and are refused. Commands can be
  pinned to the top, hidden and given another shortcut there, and the ones run
  last come first. See [Command palette](#command-palette).
- Right-clicking a node in Projects, a test in Test Results, a row of Language
  Servers or a place in the editor opens a context menu of the commands that
  apply there: Open (files and targets with a source), Build, Run, Test and
  Close Project; Rerun Tests and Rerun Failed Tests; Restart Language Server,
  for that server only; Cut, Copy, Paste and the main language commands of the
  Go and Code menus. Modules contribute existing commands to a named context,
  and each command's availability rule enables or disables its item; what does
  not belong to the place is left out. The right-click selects the item under
  the pointer, or moves the editor's cursor there, before the menu opens;
  inside a selection the selection stays and the Go and Code commands act on
  the clicked word. The Menu key and Shift+F10 open the menu from the
  keyboard; Escape closes it without running anything. See [Context
  menus](#context-menus).
- Settings are typed values that modules register with the platform, with a
  default and a description. They are read from the user settings file
  (`--settings`, by default `$XDG_CONFIG_HOME/retrowork-demo/settings.toml`)
  and the active project's `.retrowork/settings.toml`; the project file
  overrides the user file, which overrides the default. Saved changes apply
  while running; an invalid file is rejected whole with file, key and reason,
  and its last valid values stay. File > Settings… (Ctrl+,) finds settings by
  words, changes them with a control of their kind, and opens either
  file in the editor. See [Settings](#settings).
- The line above a text names the project, the folders, the file and the
  declarations around the caret. A folder is shown in Files, and a declaration lists
  those beside it and leads there. The title of the window names the file and its
  project.
- View > Source Text zooms, wraps long lines, shows whitespace and indent guides and
  hides the line above the text; View > Code Folds folds and unfolds blocks; Edit > Add Caret adds a
  caret above, below, at the next or at every occurrence of the selected text. An
  edit at several carets is one change for undo, the language server and the
  file. Folds come from the grammar of the file's language and are not kept
  after a restart. View > Window Zoom sizes everything in the window.
- Editor and appearance settings: `editor.font-family`, `editor.font-size`,
  `editor.tab-width`, `editor.insert-spaces`, `editor.soft-wrap`,
  `editor.show-whitespace`, `editor.indent-guides`, `workbench.scale` and
  `workbench.theme` (`light`, `dark`, `system` or a named theme) apply to the
  open editors and the whole workbench when the settings file is saved. Tab and automatic
  indent insert the indentation in effect; a `rustfmt.toml` (Rust files) and
  then an `.editorconfig` take precedence over the two indentation settings,
  and the status line shows the result and its origin. See [Editor and
  appearance](#editor-and-appearance).
- Go > Back (Alt+Left) and Forward (Alt+Right) return through the places that
  jumps left: another file, or more than ten lines away in the same one. A
  closed file reopens, a removed one is skipped with a message and places are
  clamped to the current text. The history holds 50 places each way for the
  session only. See [Back and forward navigation](#back-and-forward-navigation).
- File finding is the File Finder module (`plugins/file-finder`). Ctrl+P, or
  Go > Find File, opens a list over the window: first the files used last, then
  the fuzzy matches of what is typed, from every open project. Enter or a click
  opens a file and closes the list. Enter also works before the matches are
  listed. See [File Finder plugin](#file-finder-plugin).
- A jump to a place that is not on screen leaves up to eight lines above it.
- Rust sources (`.rs`) are highlighted by GPUI Kit's Tree-sitter editor
  integration with the `tree-sitter-rust` grammar. The editor module names the
  language in `SourceModel::language`, following Save As; the workbench hands
  it to the editor and shows it in the status line. GPUI Kit reparses edits
  incrementally within 2 ms on the UI thread, while larger
  files and slower parses finish in a debounced, cancellable background parse,
  and a background tree whose text has changed is discarded. Closing a
  document drops its editor, parser, tree and pending parse.
- TOML, YAML, JSON, Markdown, HTML, XML, shell scripts, makefiles, Dockerfiles
  and patches are highlighted in the same way and have their comment markers,
  automatic pairs and usual indentation. INI files, such as `.editorconfig`,
  and ignore lists have comment markers but no colors. A file is recognized by
  its name, its extension or the program in a first line that starts with
  `#!`. Files of these types have no Outline.
- In the active Rust source, rust-analyzer refines the foreground for types,
  traits, functions, macros, mutable bindings, lifetimes, unsafe operations and
  what format strings insert, in every theme. During indexing or without a ready
  server, Tree-sitter supplies the colors. After an edit the colors stay with
  their text until those for the current text arrive. Switching away cancels
  pending work. The live `editor.semantic-highlighting` setting defaults to
  `true`. Sources over 256 KiB or results over 16,384 tokens use syntax colors
  with a limit message on the editor status line.
- When the caret rests on a name, the server says where the file mentions it. The
  editor fills those places lightly, the ones that change a value more strongly,
  and marks them along the scroll bar. The marks stay while the caret goes from
  one of the places to another. An edit, another name or a selection over several
  lines takes them away. The live `editor.mark-occurrences` setting defaults to
  `true`.
- Rust sources in Cargo projects are analysed by rust-analyzer through the
  Language Servers module (`plugins/language-server`), a reusable client built
  on `lsp-server` and `lsp-types`; `plugins/rust` holds all rust-analyzer
  configuration. One server starts at the Cargo workspace root for the first
  Rust file and serves all open packages there. Standalone packages and
  nested workspaces have separate servers. Servers receive
  the full text of every open, edited, renamed and closed document with a
  version that grows with each change, and are restarted from Tools > Restart
  Language Servers. One that crashes starts again by itself, up to three times
  within three minutes.
  Queues and waiting requests are bounded; crashes, start failures and stuck
  servers are reported with the reason and the way to recover.
- **Code > Expand Macro** (Ctrl+Alt+M) displays rust-analyzer's recursive
  expansion at the caret, including from unsaved Rust source. Each result is
  a Rust syntax-highlighted snapshot named for the macro and source location.
  The read-only tab has no save, file-search entry or session restore.
  An edited, moved or closed source marks it stale. Rerun from the source
  to refresh. Unavailable expansions report the reason, including the effect
  of the project policy for procedural macros. A null server reply can also
  mean the call is unresolved or unsupported. When expansion reports errors,
  a read-only plain-text tab shows the full rust-analyzer report, including
  any partial Rust and diagnostics.
- **Run > Rust Project Settings** shows the active Cargo project's build-script,
  procedural-macro and check-on-save policy. All start off, and permission to
  run project code is confirmed and stored locally for the workspace. Macros
  require build scripts. The dialog shows when generated code analysis is
  incomplete. Policy changes restart the workspace server with unsaved
  document text intact.
- The status bar shows startup and current server-reported work, then
  returns to **Analysis ready** when the work completes. It names a project
  only when the work belongs to one other than the active project, which the
  workspace status already names. Work with a reported percentage shows a
  bar, other work a spinner; both stop when the work ends, fails or the
  server goes idle. It shows **Analysis unavailable** with an error icon if
  the server fails, and with a warning icon **Analysis not responding** after a
  request without an answer in time and **Partial analysis** if the server reports
  missing parts. If the selected project's workspace lookup fails, the status
  includes its failure alongside any active work from another project.
- Status labels stay short: a narrow window cuts the transient message first.
  What a label's icons stand for, scopes, configurations, Cargo progress lines
  and full paths are in its tooltip. The status message and the line below an
  editor shorten absolute
  paths to their last part and show the full text on hover. Errors and warnings use different icons, so they differ without
  color. The editor status line keeps its cursor position after a long state
  such as a failed save, which it shortens to **Save failed** with an error
  icon; a conflict with the file on disk has a warning icon. Empty navigation or assistance answers during
  loading, including renames that change no files, say that results may be
  incomplete.
- **Project Health** lists discovery failures, language-server failures and
  failed builds. A warning mark appears on the corresponding Projects node.
  Double-click a Retry or Restart action to recover. Marks clear after
  successful discovery or build, or when restarting the failed server.
  The last ten distinct discovery failures and current project health are
  kept for this application session.
- **Project > Project Health** reports the Rust toolchain, `rustc` version and
  rustup selection reason for each Cargo workspace. Cargo actions, checks on
  save and rust-analyzer use the reported workspace toolchain. It also shows
  how rust-analyzer was started. A missing component has a toolchain-specific
  install command when rustup manages the installation. Systems without rustup
  use PATH. Both modes preserve the configured lookup order for non-Rust
  tools. Installing tools is a manual step. Missing Rust sources limit
  standard library analysis. Initial discovery errors include toolchain
  details alongside Retry Discovery. Toolchain files, rustup settings and
  installed tool changes refresh the project in the background even if the
  manifest is temporarily invalid. Existing tasks continue with their original
  launch. Known members use the workspace's Cargo for lookup. Restart Language
  Servers checks tools again for standalone Cargo workspaces.
- **Tools > Show Language Server Log** opens the active project's server
  stderr tail and a recent protocol trace. An interactive request that waits
  eight seconds for an answer is cancelled. Server-reported work gives the
  request a fixed thirty-second limit from when it was queued. A search through
  the whole project and the first request of each kind have a minute. Project
  Health shows the timeout until a new action gets a reply or the server is
  restarted.
  Results from a cancelled request or replaced process are discarded.
- Closing a workspace project stops and reaps its rust-analyzer while
  keeping source tabs and unsaved text open. Reopening the project starts
  the workspace server again with those edits. Each server uses one
  workspace-root build configuration. Cargo resolves membership from the
  manifests on file open. Project Health shows a failed lookup for its owning
  project. Retry Workspace Lookup reruns the resolver after a manifest repair.
  Discovery failures use the folder's resolved identity where possible.
  Open Cargo projects follow saved and external changes to workspace manifests,
  the workspace lockfile, toolchain file and local Cargo configuration. Use
  **Project > Reload Project** to request the same background discovery.
  The last good model stays visible after a Cargo error, with a retry in
  Project Health. File additions, removals and renames reconcile the open
  logical folders, using the last valid mappings if RetroWork settings become
  invalid. Unchanged selections, editor tabs, tasks and launch choices survive.
  Workspace input or metadata changes make rust-analyzer read the workspace
  again, including edits made before the first watch attaches. It keeps
  answering meanwhile; only another toolchain or other build settings start it
  anew, with the current editor text.
  Refresh covers workspace inputs on disk,
  including member manifests, and skips watches under build output, VCS and
  RetroWork state directories. A bounded, nonrecursive watch set covers known
  external members and falls back to periodic reconciliation when watches are incomplete.
  An open Rust file follows its new workspace after a membership change.
  Reopened projects retain valid saved launch choices when a target disappears.
- **Workspace Packages** shows Cargo members and marks the default members.
  It lists library, binary, test, example, benchmark and build script targets
  by kind. Build scripts belong to their package action. Run requires an
  executable target. Each package's **Dependencies** row shows normal, dev
  and build dependencies and expands the locked graph as requested.
  **More dependencies** continues lists that reach the tree’s rendering limits.
  The packages of a workspace with more than five start closed; the one that the
  user works in opens.
- Each Cargo target expands to its **modules**, as the sources declare them:
  inline, in files, in `mod.rs` and with `#[path]`. The tree follows unsaved
  edits and the build configuration. A row shows its `cfg` conditions, whether
  the build leaves it out and whether its file is missing. It opens the file of
  its module, and **Open Declaration** leads to the line that declares it.
  The tree needs no language server. Modules that only a macro declares are
  not listed. Modules for tests come after the others and have their own icon.
- **Go > Go to Test or Tested Code** (Ctrl+Shift+T) switches between the code at
  the caret and a test in the same file that mentions it, and remembers the
  place in both.
- The package's **Dependencies** context menu runs Cargo to add and remove
  normal, dev and build dependencies. Add accepts `name@version` and optional
  features. Remove accepts the manifest key and dependency kind. Update accepts
  a Cargo package specification or refreshes the entire workspace lockfile
  when left blank. The confirmation displays the command and working directory.
  Save or discard unsaved workspace manifest or lockfile changes first.
  Build Output shows Cargo's output and errors. The project refreshes on
  completion, failure or cancellation and preserves Cargo's writes. Cargo
  configuration supplies registries and credentials. Use the manifest editor
  for path, Git, renamed and target-specific declarations.
- Dependency discovery runs offline with an existing lockfile. A missing
  lockfile or uncached dependency leaves workspace targets and declaration
  details available, with a retry in Project Health. Resolved versions and
  features reflect Cargo's default selection across platforms, independent of
  the active build configuration.
- Registry, Git and non-member path sources in the discovered graph are
  read-only. Projects and Go to Definition open them, and Go to Definition,
  Show Documentation and Find References use the owning workspace's analyzer.
  The same holds for the source of the standard library, when the project's
  toolchain has the `rust-src` component.
  Git checkout ownership includes shared modules outside the package
  directory. When reload makes a local dependency a workspace member, its
  existing tab keeps its draft and becomes editable if the file is writable.
  Find File excludes dependency sources until you turn on **Dependencies**
  below its list. Opening a result still uses a read-only tab.
  Cache protection also covers workspace-relative Cargo homes before dependency
  resolution. Clean dependency tabs follow disk changes.

- **File > New Project** takes a package name and binary or library choice,
  then asks for its parent in the system folder picker. Enter in the name
  field chooses Binary. **Project > New Package** uses the same form with the
  active Cargo workspace root as parent. Cargo generates a single direct
  child and owns any workspace manifest edits. After creation, RetroWork
  opens the project or reloads the original workspace and reports
  when Cargo leaves the package out. Cancelling before submission has no disk
  effects. Existing destinations are refused, and files Cargo leaves on
  failure remain in place. If discovery fails after creation, the status and
  Output identify the created path and point to Open Folder or Reload
  Project.
- rust-analyzer's diagnostics are underlined in the editor and listed in
  Problems after the build's problems of the same severity, errors first.
  Beside the list stands everything about the chosen problem: Cargo's complete
  compiler text in colour, links to the other places it names, and rustc's
  explanation of its code or the server's link. Ctrl+. and Ctrl+Shift+. go
  through the problems from the editor, the status bar names the one on the line
  of the caret, and Ctrl+F1 shows it in the list. A failed build brings the list
  to the front. No text opens over the source under the pointer. The errors of
  builds, runs, tests and checks are underlined as well, in files opened later
  too, and all of them move with their text while it is edited. The Go menu
  offers Definition, Declaration, Type Definition, Implementations, Call Hierarchy, References,
  and Document Symbols. Call Hierarchy lists direct incoming and outgoing
  calls. Ctrl+T opens a list over the window that finds functions, types
  and other items of the workspace by a part of their name, also before a file is
  open. Go and Code
  actions use the server's advertised capabilities and give a disabled
  reason in menus and the palette. References and calls are listed as lines of
  code that follow later edits. A successful save in a Cargo workspace with
  **cargo check** or **cargo clippy** enabled schedules a saved-source check.
  Its diagnostics replace the preceding check and the last build in Problems. A
  newer save cancels the running check and replaces the one pending request. Saves in discovered workspace members outside the root
  also trigger checks. Successive checks reuse the project's private Cargo
  artifacts until checks are disabled or the project closes. Artifact cleanup
  runs in the background. Problems reports incomplete results when a record
  exceeds the size limit or Cargo exceeds the diagnostic count limit.
  Cargo can run scripts and macros during a check even when those are off for analysis.
  With check on save off, compiler-only diagnostics still appear after Build.
- Outline, below Projects, follows the active source and its unsaved edits.
  Hide or show it from View or with Ctrl+Alt+U. Parent and child
  symbols each jump to their declaration, and the innermost symbol containing
  the caret is highlighted and scrolled into view when the caret moves, also
  when it returns from a line without a symbol.
  Background refresh leaves focus alone and
  discards replies for old text or tabs. The list is capped at 1,000 symbols,
  requires a language server with document symbol support and uses the
  hierarchy provided by that server. Rows show the kind of a symbol and its
  signature, and keep the order of the text or are sorted by name or by kind
  (setting `editor.outline-order`).
- Completion, rename and code actions run only from the Code menu or their
  shortcuts; there are no automatic popups, hover text or inserted virtual
  text. Completions and code actions are chosen from a list at the caret.
  Completions show their kind, their type, the letters that match, and the
  documentation of the selected one; a function is inserted with the names of
  its parameters. Tab goes through these, and through what a code action leaves
  open.
  Rename Symbol (F2) asks for the new name in a dialog, as an extraction does
  for what it takes out, and says at once when nothing can be renamed. Repeat Change
  Elsewhere makes a rule from a change at the caret and does the same to all
  code of this form, and Replace Structurally takes a typed rule. Show
  Documentation (Ctrl+Alt+D) and Signature Help (Ctrl+Shift+Space) open the
  Documentation pane on the right, which follows the caret while it is open and
  not pinned. Show Types (Ctrl+Alt+T) opens a pane with the types and lifetimes that
  the function at the caret leaves out. Multi-file edits and edits to closed
  files show a diff with Apply and Cancel. Code > Undo Language Edit restores
  the last complete change when its buffers and disk files still match.
- Documents have non-reused IDs within a platform instance. Closing another tab
  cannot redirect a retained event. Source buffers belong to open documents;
  bounded background reads and diagnostic reopen navigation are implemented.
- Cargo supports discovery, scoped Build/Run/Test/Stop, diagnostics and editable
  source navigation. Every project has named build configurations (Cargo
  projects start with Debug and Release) and named run configurations. The
  toolbar selectors and the Run menu choose the active ones; Run > Edit
  Configurations… (Alt+Shift+F10) opens a dialog that creates, duplicates,
  renames, edits and deletes them. Every action plans through one path that
  takes the profile, features, target triple, Cargo arguments and environment
  of the active build configuration; defaults still honor Cargo default
  members. See [Build and run configurations](#build-and-run-configurations)
  and [Cargo configuration and test results](#cargo-configuration-and-test-results).
- Test Results (bottom dock) lists the last test run, its suites and their
  tests with an icon for each state, failures first, and shows beside the list
  what the selected test printed. Enter opens the place of a failure, or the
  test. Rerun Tests (Shift+F6) and Rerun Failed Tests (Ctrl+Shift+F6) repeat
  the run's project and options. Output that the harness did not report in a
  recognized form is flagged, not guessed.
- Run at Cursor and Test at Cursor use rust-analyzer runnables for the active
  Rust document in an open Cargo project. The innermost runnable supplies the
  Cargo target and test function, test module, or program entry point. Module
  launches list one Cargo target and run the exact names of its module
  descendants in bounded batches. The active build configuration applies. The
  commands show a disabled reason while analysis is unavailable or no
  supported item contains the caret. A program shows its output in Build
  Output and leaves the previous test run available for reruns. The icon beside a
  test in the editor runs or debugs it, and shows whether it passed when it ran last
  since the project was opened.
- Rerun Last (Ctrl+F6) previews the original project, scope, configuration
  and any test names explicitly selected in Test Results. It repeats the last
  started Run or Test after confirmation, even from a
  different active project. Its captured settings survive configuration
  changes in the same app session. Closing the original project or removing
  its target prevents replay.
- Ninja exercises the same project/task infrastructure, including provider-owned
  target IDs, targets without source paths, shared actions and a custom Clean
  action contributed without changing a central action enum.
- File > Open Folder (Ctrl+O) is the one command for opening a folder. It honors
  existing configuration, discovers plain Cargo checkouts without writing
  configuration, and creates `.retrowork/project.toml` for unconfigured Ninja
  projects and folders without a build tool. Configuration that is invalid or
  unreadable is reported and left alone. GPUI and
  the desktop portal provide the folder picker. Multiple projects share a
  window, with independent selections, task output and diagnostics. Logical roots
  come from providers or configuration. Writable files open in the editable GPUI component; read-only files remain viewable.
  Current projects remain visible during discovery; stale results and selections
  cannot redirect project ownership.
- The inbox holds at most 256 completions. Submission is explicitly nonblocking
  or worker-blocking and returns rejected work. Each pump starts at most 32
  callbacks within a 4 ms scheduling window, then yields through GPUI's next-frame
  callback. Individual trusted callbacks cannot be preempted.
- Checkpoints pair pixels, semantic state and trace by decoding an automation-only
  frame marker painted in the same scene. Stale pixels cannot satisfy the check.
  This establishes X-server image correspondence, not physical display timing.

## Evidence

### Bounded gate evidence

- **What is exported.** The native runner fails a scenario whose declared
  checkpoints are missing as it finishes. `retrowork-evidence` requires every
  scenario of the native suite to have passed with that evidence. It copies
  the end-to-end report, the coverage summary and the files of the native
  scenarios whose modules changed since main. A file with the same bytes as
  one already exported is stored once, and the step names the file that
  stands for it.
- **Budget.** An export over 120 files or 96 MiB is not copied. The step then
  exports only the last declared checkpoint of each changed scenario and names
  them; if that is still over, it fails with the count, the total and the five
  largest files. See [Evidence](testing.md#evidence).
- **Measured.** In one passing gate run on 2026-11-25 with
  `KTASK_ARTIFACT_DIR` set, when the list held the two editing scenarios, the
  step printed `46 files, 25.1 MiB` copied,
  after leaving out five duplicate checkpoint files. The count moves by a few
  files between runs because the number of byte-identical checkpoints varies;
  both stay far below 120 files and 96 MiB.
- **Tests.** Unit tests in `crates/testkit/src/evidence.rs` export a bundle
  within budget, refuse one file over the count limit and one byte over the
  size limit with nothing copied, refuse an export directory holding a
  directory or a symbolic link, replace an existing export file without
  changing its hard links, count files already in the export
  directory toward the budget, store byte-identical files once (also when
  longer than one comparison chunk), export only the report and the summary
  for an empty review list, and check but do not export a scenario outside
  the review list.

### Session restore

- **Where it is kept.** The platform's state file in the state directory
  (`state.json`), local to the machine and never inside a project. Modules
  add their part through `SessionState`; Projects keeps the open project
  directories in opening order, each tree's selected item, the active project
  and the recent projects (at most 10, newest first, duplicates dropped).
  Source documents keep their cursor. A snapshot is also submitted when
  shutdown begins, before modules stop, so cursor moves without a platform
  turn are saved.
- **The window.** It opens as large as it was, maximized if it was that;
  `--window-size` overrides both. The very first window takes 85 % of the
  screen.
- **Reopening.** Tabs reopen before the first frame in their saved order;
  the editor checks only metadata and that the file opens for reading, and
  reads the files on its worker in the same order. First loads wait in a list
  that the worker reads from only when its queue of saves and reloads is
  empty. Restored tabs open through `DocumentFactory::open_restored`, which
  is not limited, so any number of tabs come back and none is refused as busy;
  an ordinary open is refused as busy while 16 first loads already wait.
  Projects reopen one at a
  time through the discovery worker with Open, then the saved active project
  becomes active again and the status says `Restored N projects`, adding how
  many could not be reopened. A saved selection that no longer exists is
  reported and the project item is selected instead.
- **What is skipped.** A missing, non-regular or unreadable file and a folder
  that is gone or has no configuration are skipped and named in Output. A
  reopened file whose first load fails, for example because it is no longer
  text or exceeds the 64 MiB limit, is closed when the load reports, named in
  Output with the reason, left out of the next saved session, and taken off
  the restored count in the status; a neighbouring tab becomes active. A file
  opened by hand that fails to load keeps its tab and shows why. Stop
  during the restore leaves the remaining projects closed and says how many.
  A saved session that cannot be read is treated as empty.
- **Empty start.** `--no-restore` (`PlatformBuilder::start_empty`) opens no
  documents or projects, keeps the recent projects and saves the empty
  session as usual, so the next start begins empty too.
- **Crash recovery.** Unsaved text stays in the recovery file. Restoring a
  draft opens its document by key, so a tab the session reopened receives the
  text without a second tab; a draft whose file the session skipped stays
  offered.
- **Tests.** `crates/platform/tests/platform.rs` covers module sessions, a
  module that is not loaded, the shutdown snapshot, skipped documents and an
  empty start; `plugins/editor/tests/editor.rs` covers cursors of active and
  inactive tabs, missing and unreadable files, a session of 41 tabs behind a
  4 MiB first file, and files that stopped loading;
  `plugins/projects/tests/projects.rs`
  covers projects, selections and the active project across restarts,
  skipped folders and folders that lost their configuration, which is never recreated, the configuration
  file left byte for byte, Stop during a restore, unreadable sessions, the
  bounded recent list and removal of entries that are gone; `apps/demo`
  covers `--no-restore`. The native XTEST workflow
  `session-restore-across-restart` opens a Cargo project, two plain projects
  and three files by keyboard and pointer, leaves cursors in two tabs, a
  comment on a line and a target selected, exits through File > Exit, deletes
  one project and one file, and checks tabs, order, active tab, cursors, the
  comment, selection, the skipped items in Output, Recent Projects (reopen and
  removal) and a `--no-restore` start. It keeps screenshots, frame snapshots,
  traces and each instance's state file. `retrowork-evidence` fails unless the
  scenario passed and the six checkpoints `before-exit`, `restored`,
  `restored-comment`, `recent-projects`, `empty-start` and
  `recent-project-in-empty-start` each have a screenshot, snapshot and trace;
  while the scenario is under review it exports them, the state files and exit
  reports of the three instances as `session-restore-across-restart-*`.
- **Limits.** While projects reopen, Open Folder reports that discovery is
  running and Recent Projects is disabled. Collapsed tree folders, editor
  scroll positions and selections other than the cursor are not restored. A
  state directory has one window: a later start gives it the files and folders
  of its command line and ends.

### Editor groups

- **Groups.** There are one or two groups. Splitting shows the active
  document in the other group, created on the right or below, and gives it
  the focus; splitting again with two groups changes the direction. A group
  gets the focus from a click anywhere in it, from Focus Other Group
  (Ctrl+Alt+Shift+O) or from a command that opens a file there. Its front
  tab carries the accent colour.
- **Sizes.** The divider changes the first group's share of the area, and
  Window > Grow Group and Shrink Group change the focused group's by 10%; each
  group keeps at least 15%. The share, the direction, each group's tabs and
  front tab and the focus are saved with the session.
- **Closing.** Close Group (Ctrl+Alt+Shift+W) moves the group's tabs into the
  other group, after its own, and a document both show keeps one tab.
  Closing a tab of a document that the other group also shows closes only
  that view, without asking to save. A group left without tabs closes, and
  Reset Layout leaves one group.
- **One file twice.** Each view has its own editor. One holds the undo
  history and reports edits once; the other is read-only and receives each
  batch of edits as one change. The editor with the history is in the group
  with the focus when that group shows the document in front, and else in a
  group that does, so text that formatting or another tool puts in the
  document is shown at once. Moving there, it trades places, carets and
  scrolling with the other editor. A view behind another tab keeps its caret
  and scrolling, also while the other group opens the file for the first
  time. When a view closes, the editor with the history takes the remaining
  view's caret and scrolling. A tool's change moves the caret of a view
  without giving it the keyboard unless its group has the focus. A Find or
  Go to Line bar follows the editor with the history.
- **Tests.** `crates/platform/src/groups.rs` and
  `crates/platform/tests/platform.rs` cover splitting, focus, sizes,
  closing, saving and restoring; `crates/workbench/src/workbench/sources.rs`
  undoes in one step a word typed in the other view, keeps the history
  through the close of the view that held it, shows a tool's change in the
  group without the focus while the keyboard stays in the focused one, and
  shows it in a view while the other view is covered. The `editor-groups`
  scenario runs headlessly. The headless restart test
  `session_is_restored_into_the_window_after_a_restart` checks a log shown
  below another with the lower group grown.
- **Limits.** Tabs cannot be dragged between groups. A table's filter field is
  shown in one group only.

### Settings

- **Registration.** `ActivationContext::setting` takes a
  `SettingDefinition<T>`: a `section.name` key, a typed default, a description,
  and optionally a check, `restart_required` and `user_only`. Malformed or
  taken keys, empty descriptions and defaults that are not TOML values or fail
  their own check reject the module; a module that fails later leaves no
  setting behind. Bundled settings: `file-finder.result-limit` (Find File
  lists at most this many matches, 1–200, default 200, applied on the next
  draw) and `workbench.restore-documents` (reopen the last session's
  documents, default true, needs a restart, user file only).
- **Files and precedence.** Default, then the user file, then the active
  project's `.retrowork/settings.toml`. The project file follows Projects:
  opening, closing and selecting another project's tree item switch it.
  `Settings::entries` gives each setting's value in effect, its source
  (default, user file, project file), default, description and any value
  pending a restart.
- **Checking.** A file with an unknown key, a top-level key, a value of the
  wrong type, a refused value, a user-only setting or one that needs a restart
  in a project file, a syntax error, more than 1 MiB, a path that is not a
  regular file (such as a FIFO, which never blocks start-up) or a read error
  is not applied at all. The last valid
  values of that file stay in effect; each problem is reported once with file,
  key and reason in the Output and on the Settings page. Start-up continues
  with defaults.
- **Live changes.** A `notify` watch on the folders of both files, or on their
  nearest existing ancestors while they are missing, rereads them after each
  change, including atomic replacement and folders created, removed or
  recreated while running. Opening and reading are ignored, so a read causes no
  further reads; bursts are coalesced into one read on the UI thread, and a
  change made while the inbox is full is read once it drains. A setting that
  needs a restart keeps its start-up value, says that the new value applies after
  a restart, and can be set only in the user file, because it is read before any
  project opens.
- **Settings page.** File > Settings…, Ctrl+, and Ctrl+Alt+P open it with the
  keyboard in the field that finds settings. All words must be in the key, the
  explanation or the name of an option. The list below the field has the sections
  that have such settings. A setting has a switch, a list of options or a field
  for a text, a number or words, depending on its type. A value reaches the user's
  file at once, and a refused one stays in its field with the reason. Reset takes
  the value out of the file. A value from the project's file is only shown, and
  so is a list with parts, such as the user's profiles, which commands change.
- **Writing the file.** A changed or removed value leaves everything else in the
  file as it is, comments included. A file that could not be applied afterwards,
  because of a mistake elsewhere in it, is not written; the reason names the
  mistake. Open Settings File and Open the Project's File create a missing file
  with every applicable setting described in comments.
- **What stays out.** Open documents, active configurations and machine
  values stay in the existing state files. The created files say not to store
  secrets; no setting holds one.
- **Tests.** `crates/platform/tests/settings.rs` covers registration,
  precedence, every rejection, live reload through the watcher, that a read
  causes no further reads, folders created and recreated while running, a
  save while the inbox is full, restart values across two starts, a FIFO as
  settings file, created files, written and removed values, and
  `workbench.restore-documents`; unit tests of the workbench cover the controls of
  the page and what they write;
  `plugins/file-finder` and `plugins/projects` tests cover the result limit
  and the active project's file. The native XTEST scenario
  `settings-precedence-and-live-reload` opens the page by menu and shortcut, finds
  settings, changes a number, a choice and a switch, edits the project's file in the
  editor, and checks Find File's limit, an externally written invalid file and the
  switch between two projects. The settings code is in the line-coverage scope of the
  platform. No performance run was made.

### Keyboard shortcuts

Tools > Keyboard Shortcuts (Ctrl+Alt+Shift+K) lists what the command palette
offers with the shortcuts in the workbench and in the editor, and marks the
ones the user changed. Search by command name, menu, ID or key. A click on a
row, and Alt+Enter in the palette, open a dialog that waits for the new keys.
It names the commands those keys run now, or what they do in a text field, and
refuses keys that would swallow typing. Save writes the keys for both contexts
to the keymap file, Remove takes the shortcut away, and Use … brings the
default back; the other lines of the file stay as they are. An assigned chord
is taken from commands that have it by default.

Open Keymap File creates and opens the user `keymap.toml`
beside the settings file when its path is UTF-8. A saved or externally
replaced file takes effect without restarting, including edits to the target
of a symbolic link. Removing the file restores the NetBeans-style defaults.
Use one assignment per line, such as
`editor."workbench.show-settings" = "ctrl-alt-shift-y"`, or `false` to remove
a binding. With `{ key = …, args = … }` an entry is about the command with
those arguments only. Errors identify the file and line while other entries still
apply. Conflicts between two entries of the file name the commands and scope.
Menu hints follow the effective binding for their context; of several shortcuts
of a command they show the first.

The user file accepts single keystrokes and is limited to 64 KiB. Workbench
and Editor scopes cover contributed commands. The dialog assigns one shortcut
for both scopes; different ones need the file. Project-specific maps, key
sequences, and shortcuts internal to widgets are outside this feature. An
unreadable file leaves the previous bindings in effect until the next change.

The `keyboard-shortcuts` scenario runs through headless GPUI. It exercises
the menu, default and edited shortcuts, search, and the file button. It
checks warnings, context isolation, menu hints and recovery after an
oversized replacement. The headless test
`a_shortcut_is_changed_by_pressing_the_new_keys` assigns keys from the palette
and from the list, takes keys from another command, removes a shortcut and
brings the default back.

### Editor and appearance

- **Themes.** View > Theme offers light and dark versions of COSMIC, COSMIC
  Ember, GNOME Adwaita, KDE Breeze and High Contrast, plus user themes.
  COSMIC Auto follows light and dark mode and uses the desktop accent when
  the Linux Settings portal provides one. Same as the Desktop follows mode
  with the original Light and Dark palettes.
- **Settings.** `editor.font-family` (empty: the theme's monospace font),
  `editor.font-size` (6–72, default 13), `editor.tab-width` (1–16, default 4),
  `editor.insert-spaces` (default true), `editor.soft-wrap` (default false),
  `editor.show-whitespace` (default false), `editor.indent-guides` (default
  true), `editor.breadcrumbs` (default true), `editor.continue-comments`
  (default true), `workbench.theme` (default `light`) and `workbench.scale`
  (50–300 percent, default 100, only in the user's file). Values come from the
  user and project settings files like every setting and apply to open editors
  at once; the project file may set them.
- **Line ends.** A save removes blanks at the ends of lines and adds a last line
  break when an `.editorconfig` asks for it, or else as `editor.trim-line-ends`
  (`none`, `edited`, `all`; default `none`) and `editor.final-line-break` (default
  false) say. A save before a launch or into the index does not.
- **Automatic saves.** With `editor.auto-save` set to `leaving`, a changed file is
  saved once another file or window gets the keyboard. One with a conflict or a
  failed save waits for the user.
- **Local history.** Each save keeps the text that it writes and the one before it.
  A change by another program to an open file keeps both, too. If the application
  changes or removes a closed file, for example with a discarded change, a replacement
  in files or a rename, the old text is kept. File > Local History (Ctrl+Alt+L)
  compares the file with one of them, in a review where it can be edited, and restores
  it as an edit that is not saved. A renamed or moved file takes its versions along.
  There are up to 100 of them and 16 MiB for each file, and 256 MiB in all, for
  `local-history.days` (default 30, only in the user's settings). What another program
  does to a closed file is not seen. The history of a file that is gone cannot be
  opened yet.
- **Indentation.** The widget's own Tab key and automatic indent (Enter after
  a `{`) insert one level: spaces or a tab character. For a file, part by part
  (width and tab/space): `rustfmt.toml` or `.rustfmt.toml` in its folder or
  above it (Rust files; `tab_spaces`, `hard_tabs`), then `.editorconfig`
  (`indent_style`, `indent_size`, `tab_width`, read with `ec4rs`), then the
  settings. The status bar shows `Spaces: 4` or `Tabs: 2`, and its tooltip where
  that comes from, such as `rustfmt.toml`; the automation probe is
  `doc.indentation`, and `doc.font` reports the family, size and row height the
  editor laid out.
- **Theme.** The workbench is light or dark with the component library's two
  themes, or follows the desktop (`system`). Two more themes have a high
  contrast: text has at least 7:1 on its background and 4.5:1 on a selection.
  Theme files in the library's format add others, which are listed with them
  and read again when they change. Syntax highlighting, diagnostics underlines
  and the Output, Problems and status tones use the theme's colours; tones are
  mixed toward the text colour for contrast. View > Theme and the palette's
  Theme entries write the choice to the user settings file.
- **Zoom.** `workbench.scale`, View > Window Zoom and Ctrl+Alt+Shift with `=`,
  `-` or `0` size the whole window, with the source text. Docks grow with it,
  and the size of the source text can be changed on its own.
- **Limits.** The editor has the theme of the window, and there is no colour
  editor or per-language font. Switches, scrollbars and fold arrows of the
  library do not follow the zoom. `.editorconfig` and `rustfmt.toml` are read
  when a document loads or changes its name and when one of them is saved in
  RetroWork; another program's change to them applies after the document loads
  again. Each of these files, and `.rustfmt.toml`, is opened without blocking
  and must be a regular file of at most 64 KiB; any other (a FIFO, a larger
  file) is ignored with a warning in Output. Their parts other than
  indentation and line ends are ignored (`charset`, `max_width` and the like).
  A value outside 1–16 columns in them is ignored or shortened. A font family
  that is not installed is replaced by the text system's fallback font without
  a message. `system` follows what GPUI reports for the window; a real desktop
  switch is not tested, and the test window reports light.
- **Tests.** `plugins/editor` unit and integration tests cover every
  precedence, malformed and oversized files, live settings and re-reading after
  an indentation file is saved. `crates/testkit/tests/headless/editing.rs` types Tab
  and Enter through GPUI's key dispatch for settings, `.editorconfig` and
  `rustfmt.toml` and applies theme, font and tab width from a changed
  settings file. The editor's code is in the line-coverage scope; the
  workbench is covered by the headless tests. No performance run was made.

### Build and run configurations

- **Build configurations.** A build configuration has a name, environment
  variables and provider settings. Cargo's settings are the profile (dev,
  release or a custom profile the workspace manifest declares), features,
  all features, no default features, the target triple and extra Cargo
  arguments. Cargo projects start with Debug (dev) and Release (release);
  the last build configuration cannot be deleted, nor one a run
  configuration pins.
- **Run configurations.** A run configuration names a binary, example or test
  target, its program or test arguments, a working directory, its environment,
  whether its program runs in the terminal, and optionally a pinned build
  configuration. Run launches the active one; a test target runs as Test, into
  Test Results. Without one, the "Selection" choice runs the target last
  clicked in Projects, which it names with its package when the project has
  several and its project, such as `Selection: bin app (app, workspace)`. Run
  is unavailable for a project whose default members have no binary. Build and
  Test always use the selected scope with the active build configuration.
- **Toolbar.** Build and Run follow the selectors they use and wrap with
  them in a narrow window. Their tooltips and semantic values say what they
  would start, such as `Run Slow greeting: bin slow (slow, workspace) with Debug`,
  with the shortcut. A choice Run cannot start, such as a library, is marked
  with a warning and its reason in the selector, its tooltip and its menu,
  and Run is disabled with the reason. View > Toolbar chooses icons with
  tooltips (the default), text below icons or text only; the choice is kept
  in the session, also when documents are not reopened. Buttons use icons
  of GPUI Kit's catalog; a package's toolbar item has none and shows its
  title. Document tabs whose files have the same name show the fewest last
  folders that tell them apart.
- **Toolbar tests.** `plugins/projects/tests/projects.rs` checks the
  selector's labels, the reason a library cannot run and what Build, Run
  and Test say for the selection and for a run configuration; a unit test
  in `crates/workbench/src/workbench/render.rs` checks the folders tabs
  show.
- **Cargo options.** Debug passes `--profile=dev` (Cargo would otherwise
  test with its `test` profile), Release `--release`, a custom profile
  `--profile=NAME`. Extra Cargo arguments that set what a setting or the
  planner owns, such as `--profile=missing`, `--release`, `-F x` or
  `--target`, are refused with the setting to use. `default` is accepted
  only for packages that declare it.
- **Working directories.** Run starts Cargo in the run configuration's
  directory with `--manifest-path`. Test keeps Cargo in the workspace and
  sets a Cargo runner, `env -C DIR`, for the exact target triple (the
  configuration's, or the host's from `rustc -vV`), so the test executables
  start in the directory. Such a run always passes that triple with
  `--target`, so a target set only in Cargo configuration or
  `CARGO_BUILD_TARGET` is not used for it (artifacts go under
  `target/TRIPLE/`); set the target in the build configuration instead. That runner takes the place of the user's own
  runner for the run; doc tests are not moved; an unknown host triple
  refuses the test with the reason.
- **Displayed command lines.** Build Output shows a command as it would be
  typed: without the launcher and the variables that pin the toolchain, and
  without the options that make Cargo report to the IDE. It quotes every
  argument that a shell would change, with shlex; values stored on this
  machine stay hidden.
- **Dialog.** The configurations are rows of a tree, and the selected one is
  a form beside it. A choice or switch applies at once, a text on Enter, when
  its field is left, and before anything else in the dialog. A refused text
  stays with the reason below it, and holds up the rest until it is corrected
  or taken back with Escape. The variables of this machine are covered until
  the button in their field shows them.
- **One path.** Build, Run, Test, reruns and provider actions all start in
  `ProjectWorkspace::launch`, which rereads the shared file, checks the
  configurations, passes the build configuration to the provider's `plan` and
  adds the environment. Build Output starts with `Configuration: NAME` and the
  command, with the working directory and variables; values stored on this
  machine are shown as `<value on this machine>`.
- **Storage.** Shared configurations are `[[build]]` and `[[run]]` tables of
  `.retrowork/project.toml`. People may edit them by hand; the dialog writes
  them with `toml_edit`, changing only values that differ, so comments and
  layout stay. A change is refused if the file changed since the dialog read
  it; the dialog then shows the new content. The provider defaults are not written until something
  changes. The active choices, machine-local environment values and
  absolute working directories are stored in
  `$XDG_STATE_HOME/retrowork-demo/projects/<digest>.toml` (in memory with
  `--no-state`). The dialog shows the last two under Only on This Computer.
  Cargo manifests are only read.
- **Checks.** Feature names are checked against `cargo metadata`, profiles
  against the built-in ones and the workspace manifest's `[profile]` table,
  and target triples against `rustc --print target-list`, which runs once
  when the project opens. If it cannot run, a configuration with a target
  triple is refused with that reason. Every error names the configuration.
  A hand-edited file with errors is reported in Build Output and the dialog
  before the next action, and the last valid configurations stay in effect;
  the dialog refuses changes until the file is fixed. A project whose file
  is invalid when it opens uses the defaults and says why.
- **Missing targets.** A run configuration whose target the project does not
  have now, such as on another branch, stays in the file. Edit Configurations
  marks it `target missing`, and it can be changed or deleted there. The Run
  selector offers it again when the target is back.
- **Rust analysis.** rust-analyzer gets the features, all-features and
  no-default-features choice, target triple and environment of the active
  build configuration of the project that holds the file. Switching or
  editing it restarts only servers whose settings changed; open documents,
  including unsaved text, are sent again.
- **Limits.** Cargo may still refuse features of packages a command does not
  build, which it reports in Build Output. Profiles defined only in `.cargo/config.toml` are
  not offered. Ninja projects have no build or run configurations; their
  selectors and Edit Configurations are disabled with that reason. Shared
  file reads and writes happen on the UI thread and are bounded to 64 KiB.
- **Tests.** `plugins/projects/tests/projects.rs` (scripted provider: active
  choices kept locally across restart, dialog edits of every kind, comments
  kept, run configurations with arguments, directories and environment,
  refused deletions, hand-edited errors, and a change whose second file
  cannot be written leaving both files and what is in effect unchanged),
  `plugins/cargo/tests/cargo.rs`
  (real Cargo: Debug and Release, features, custom profile, target triple,
  run configuration with a pinned build configuration, manifests unchanged,
  hand-edited unknown profile, feature, triple and launch target, refused
  overriding Cargo arguments, a test run configuration whose test reads a
  file from its working directory in the `directories` fixture), unit
  tests in `plugins/cargo/src/lib.rs` and the native XTEST scenario
  `cargo-configuration-and-test-results`. No performance run was made.

### Cargo configuration and test results

- **Test results.** `Running` and `Doc-tests` lines start suites; `running N
  tests`, `test NAME ... ok|FAILED|ignored`, `---- NAME stdout ----`, panic
  places and `test result:` lines become events. The list has a row for the
  run, for each suite and for each test of the open suites, with an icon for
  the state and the time of the run and of a suite. A suite is open when a
  test of it failed or has no result, or when it is the only one, and one
  without tests is left out. Failures come first, with the first line of their
  message, and the first of them is selected when the run ends. The text
  beside the list is what the selected test printed, with links to the places
  that it names, or everything that the tools printed. Output and tests are
  bounded (the last 1,000 lines per test, 20,000 tests).
- **Opening a test.** Enter and a double click open the place in the project
  where a test panicked. For any other test the Rust module follows the
  modules in its name from the main file of the suite's target to the
  function, also in text that is not saved. A test that a macro makes opens
  the function that it was made of.
- **No missing suites.** A test run of a project or package goes on after a
  suite failed (`--no-fail-fast`). Cargo stops there without it, and the
  results then lack the later suites.
- **Honest gaps.** Suites with no recognized results say so; a suite whose own
  summary differs from the recognized results, announced tests without a
  result, and stopped runs are labelled.
- **Reruns and Stop.** Reruns stay inside the run's scope even when another
  project item is selected. Tests of one suite rerun in that suite's target
  only (`--lib`, `--test NAME`, `--bin NAME`); the chosen names replace the
  run's test filters, with `--exact`, and never accumulate across reruns. A
  whole suite of a run without chosen tests is run by its target, without
  names. A selection that the names cannot isolate, such as a test whose name
  another unchosen test in the run shares, or one of a suite without its own
  target after a run that did not finish every suite, is refused with that
  reason. Stop keeps finished results; a test run whose tool cannot start
  keeps the previous results.
- **Tests.** Unit tests in `plugins/cargo/src/test_output.rs`,
  `plugins/projects/src/testing.rs` and the Cargo provider; Projects contract
  tests with a scripted provider; real-Cargo tests in
  `plugins/cargo/tests/cargo.rs`; and the native XTEST scenario
  `cargo-configuration-and-test-results`, whose checkpoints are
  checked, and exported as `cargo-configuration-and-test-results-*` evidence while under review. The workspace fixture gained a `fixed`
  feature in `checks`, a `profiling` profile, an argument, environment and
  directory echo in `slow` and a `slow` test that runs until stopped. The `test-names` fixture has `smoke` tests in three targets
  of one package and in a same-named target of another, for rerun
  selection. No performance run was made.

### File Finder plugin

The file-finder experiment was promoted to the bundled `plugins/file-finder`
module and the experiment was removed. It keeps the libraries the experiment
validated: Nucleo for matching, `ignore` for traversal and ignore rules, and
`notify` for changes. The decision record is in
[decisions](decisions.md#file-finder).

- **The list.** Without any text it shows the files that were in front last,
  without the one that is in front now, so Ctrl+P and Enter go back and forth
  between two files. They are remembered across restarts. Typed text
  is matched against project and path; among equally good matches the file used
  last comes first. The matching letters are marked, the folder follows the
  name, and the project stands at the end while several are open.
- **Places.** `reader.rs:42` or `reader:42:7` opens the match at that line and
  column. A location pasted from a compiler message or a log, such as
  `--> src/reader.rs:42:7`, works too, also with an absolute path.
- **Project context.** The Projects module gained `ProjectWorkspace::open_projects`,
  which lists every open project with its root and declared generated paths.
  The finder reads that list on each render, so a closed project's files leave
  the results and cannot be opened.
- **Generated sources and dependencies.** A project declares generated files
  with `generated` logical roots in `.retrowork/project.toml` (new `Generated
  Sources` group). They are hidden until **Generated** below the list is on,
  then shown dimmed. A directory name alone never makes a file generated.
  **Dependencies** adds the sources of the packages in use. **Refresh** reads
  the projects again. The shortcuts of these buttons work while the list is
  open.
- **Incremental index.** A project is read once; opening another reads only
  that one. Changes (not file accesses) are coalesced and reduce to the changed paths, which are
  read again through the same ignore-aware traversal, without listing
  siblings. A whole project is read again only when an ignore file changes or
  events were lost. Build output,
  `.git` and `.retrowork` are never watched or listed. Directories are watched
  one by one, not recursively, so ignored trees cost no watches.
- **Bounds.** One walk visits at most 100,000 entries, the catalog holds at most
  that many files and 32 MiB of relative paths, results are capped at 200 and
  queries at 1,024 characters. Reaching a bound is shown in the summary line.
- **Opening.** The selected file is checked on a worker thread (still a file,
  still inside its project), and the project is checked again when the answer
  arrives. The file then opens through the Editor's `open_source`, so one file is
  one document however it was reached.
- **Tests.** Unit and integration tests in `plugins/file-finder` and a headless
  GPUI workflow in `crates/testkit/tests/headless/search.rs`. The module is inside the
  line-coverage scope. No performance run was made.

### Project text search

**Edit > Find in Projects** (`Ctrl+Shift+F`) shows the Search pane. Its list
follows what is typed: files with their matching lines, each with its number and
the matches marked. A search is a literal or a line-based regular expression,
with case and whole-word switches for both. One field limits it to names, folders
and paths, and leaves out those with an exclamation mark. It covers the current
project, the open files or all open projects, and starts again when these change
while the pane is shown. The text that is selected in the editor is searched at
once. The query and the switches are kept for the next start.

File Finder's ignore rules apply. A switch admits declared generated files,
library folders and conventional `vendor` and `node_modules` directories subject
to those rules. It does not search external dependency caches. Build output under
`target`, `.git` and `.retrowork` are always excluded. Open documents are searched
as they are. The summary counts files that are too large (over 4 MiB) or could not
be read; binary files are not mentioned.

The list is the one that Find References uses. Its lines follow edits, also those
made while it was hidden, and tell when a match was changed or its line deleted.
Going through it shows each place in a preview tab without taking the keyboard,
and Back returns to where that began. A longer search shows what it found so far
and can be stopped. It ends at 1,000 lines.

**Edit > Replace in Projects** (`Ctrl+Shift+H`) adds a field for the new text,
with numbered and named groups of a regular expression. The list shows the old
and the new text in each line, with check boxes for lines and files. **Replace**
applies the checked ones as one transaction: open files remain unsaved, and closed
files are written with workspace-edit recovery. Files that are read-only, were
changed, opened or closed since the search are left out and named in Output. The
list then shows the new lines. **Undo** there and **Edit > Undo Project
Replacement** reverse the last replacement of this session if each path and buffer
still matches; a conflict aborts the entire undo and reports its reason. The files
of one replacement can have up to 32 MiB with their new texts.

Not there yet: choosing a folder in the project tree for a search, and searching
in a selection.

### Rust formatting

- **Code > Format Document** (`Alt+Shift+F`) and **Format Selection** format the
  current editor text with rust-analyzer. Each successful change is one undo
  step. The cursor follows the returned edits, and its line stays where it is on
  the screen. Rust selection formatting
  uses nightly rustfmt. The formatter takes its options from the package's
  `rustfmt.toml` and its Rust edition from Cargo analysis.
- `editor.format-on-save` defaults to false. When enabled, **Save** and
  **Save All** give the server a chance to format the saved revision. Failure,
  timeout or typing during the request leaves the original save snapshot
  intact. The status and Output give the reason. Save As writes the current
  text to the chosen destination, and launch preparation uses the exact
  revisions the user approved.
- **Organize Imports** appears when the server advertises the source action.
  When the server leaves the kinds unspecified, RetroWork looks for an
  applicable edit for the current revision before showing the item.
- A null rust-analyzer reply leaves the outcome unconfirmed. RetroWork
  keeps any separate diagnostic in the Language Server Log and reports
  `rustup component add rustfmt` as guidance if the component is missing.
  An explicit empty edit list is a successful no-op.

### Explicit language assistance

The Language Servers module gained a Code menu, an Assistance view and the
commands Complete, Rename Symbol, Code Actions and Undo Language Edit. Each
sends one request for the active document's cursor when its command runs. The
editor's own completion, hover and code-action providers are not used, so no
popup or inline text appears by itself.

Show Documentation and Signature Help open the Documentation pane. Typing and
moving the caret ask the server only while that pane is on screen and not
pinned, and only once the caret rests. The answer is formatted text that can be
selected and copied. Links to items open their source, also those that the
server gives as web pages of generated documentation. Images are not loaded.

Show Types opens the Types pane, which asks for inlay hints only while it is on
screen. They stand in its own list and never in the source.

Rename and code actions can change open and closed workspace files. An edit
that touches several paths or any closed path opens a unified diff in
Assistance with Apply and Cancel. It shows paths, inserted and removed
lines, and file creation, movement and deletion. A single open-buffer
change still applies immediately and has one local editor undo step.
Code > Undo Language Edit reverses the last applied transaction, including
its disk operations.

Open buffers are checked against their session revisions and any version
sent by the server. RetroWork fingerprints workspace files before discovery.
If an answer names existing closed files, RetroWork sends the same server
their checked text through temporary document opens and repeats the rename
or selected code action. The retry must come from the same server generation
and may address only existing closed files that were synchronized. The
temporary documents close when the retry finishes or is withdrawn.
Code action retries require a unique title and kind in both server responses.

Apply and Undo reserve disk paths and run disk reads, staging, writes, and
rollback on a worker. Assistance blocks new edits while that worker holds
the transaction. Open sessions are checked again before committing any
buffer changes. A stale buffer or disk target prevents the whole transaction.
The error names the failed path and any restoration the filesystem prevented.

Resource operations use regular UTF-8 files inside the server's workspace. A
folder is moved file by file. Missing folders are made, and those that are empty
afterwards are removed. The preview shows moves between their original
and final paths and labels a move followed by deletion as Delete. An open tab
follows a move. The saved file moves on disk and the session keeps its unsaved
edits. An open deleted
file stays in its tab with its text for Save As or Undo Language Edit.
A recreated file opens separately. If a session is interrupted, the detached
draft is available to save as a copy through crash recovery.
The worker rechecks published paths before committing sessions and leaves
conflicting external changes intact. The workspace scan excludes ignored content
and build output. It reads up to 25,000 entries and 64 MiB, including rejected
contents and growth probes. Each file has the editor's 4 MiB limit. An answer
can address up to 256 paths and 10,000 edits, with 16 MiB for before and after
text combined.
Code actions that also execute a server command remain unavailable.
Individual disk writes are atomic. The transaction does not provide crash
recovery or isolation from a concurrent external writer between the
filesystem check and publication.

The platform tests exercise rollback and retry for Apply and Undo, equal-length
changes, and replaced destinations. Language Server integration tests script
cross-package renames, late changes, and create, rename and delete operations.
Rust integration tests use rust-analyzer for cross-package renames with both
sessions open and with a mix of open and closed files. They also cover a write
failure with rollback and extracting an inline module into a new file.
The headless test `a_preview_of_changes_has_the_keyboard` scrolls the preview of a
rename and applies it with keys.

### rust-analyzer diagnostics and navigation

The Language Servers module negotiates UTF-32 or UTF-16 columns, asks for
versioned diagnostics, definitions with links, references and nested symbols, and
contributes the Go commands, their shortcuts and the References view. The
workbench reports the cursor and hands diagnostics to GPUI Kit's editor, which
draws them; no custom drawing was added. Versioned diagnostics must match the
version last sent, and servers that offer pulls are asked for current diagnostics
after a dropped publication.

One bounded worker resolves the paths of an answer through links like the Editor
does and reads their files, off the UI thread, so each result is listed as its
line of code with the name marked. A result in an open document is taken from the
text that the server had. The lines then follow every edit, and a file that was
changed by another program is searched for the line when it opens. An answer for a
source that was changed meanwhile is refused.

`plugins/language-server/tests/language_server.rs` covers this with a scripted
server, `plugins/rust/tests/rust.rs` with the real rust-analyzer, and the native
`rust-analyzer-diagnostics-and-navigation` scenario with real keys and clicks.

### Text of tools

Output, Build Output, Git Output, the debug console, the log of a language
server and About show their lines in an editor that takes no typing. Text can be
selected and copied with the mouse, the keyboard and the context menu, scrolled
sideways and searched with Ctrl+F. Cargo, rustc and the program that runs give
the text its colours. A place in a file of the project, such as
`src/main.rs:12:5`, is underlined, and so is the address of a web page. A click
opens it, and Enter opens the one at the caret or the first in its line.

New lines scroll into view while the end of the text is visible, unless the user
is at work above it. Ctrl+4 gives the keyboard to Output, and Escape gives it
back to the editor.

### Problems in full

Problems is a list with the text of the chosen problem beside it, or below it
when the dock is narrow. The divider between them can be dragged. Cargo's parser
keeps rustc's code and its explanation, span labels, child notes and help with
their suggestions, and the rendered text on each diagnostic; the Language
Servers module keeps the code, its explanation link and related locations.
Nothing is read back from Build Output. The rendered text is shown line for line
in the fixed-width font, so the marks under a quoted line stay aligned, and in
the colours that rustc gives it. It can be selected, and a button copies all of
it. A tool without such a text gets one in the same form.
Below it are links to the other places it names and the explanation of the code.

Problems lists errors, then warnings, then notes, each in reported order. What
several tools report about the same line is listed once. The arrow keys
move through the list and show each place in a preview tab while the keyboard
stays there; Enter or a double click goes on in the editor. The choice is kept by
project, severity, message, code and place, so a refresh keeps it on the same
problem without opening its file again, and a problem that only moved is still found.
Once it is gone, the problem that took its row is shown. A caret moved to a line
with a problem chooses it; typing does not change the choice.

The changes that rustc and Clippy suggest can be made from the text with
**Apply** and from Code Actions in the editor, where they are listed first.
Suggestions that leave a blank to fill in and those for another file are only
shown. Each way that one suggestion offers, such as several imports, is a change
of its own. Code Actions makes a change of the open file at once; edits of
several files and of closed ones are still shown for confirmation.

Tests: `plugins/cargo/src/lib.rs` checks the details parsed from a rustc
message; `plugins/language-server/tests/language_server.rs` checks codes,
explanation links and related locations with UTF-16 columns;
`plugins/projects/tests/projects.rs` checks ordering, texts, links and the
choice across refreshes in two projects with the same file names, going through
problems from the editor, and a retained check result that must not come back
after a successful build. A headless test reads a report with the keyboard and
the pointer.

### Rust declarations, types, implementations, calls and workspace symbols

Cursor navigation uses the active source's server and the existing Editor
jumps and References view. The workspace search asks the server of the source in
front or of the active project as the query changes, and lists up to 1000 file
locations. It needs no open file: it starts the server of the project, and asks
again once that has read the project. Call hierarchy lists direct peers for up
to eight prepared items, with at most 500 rows in each direction. Command
availability reflects the current server's initialization response.

The language-server integration tests exercise these requests with the
scripted server, including withdrawal of a symbol search, interruption and
retry of a call chain, and partial capabilities in the menus and palette.

### rust-analyzer lifecycle and document synchronization

The platform gained `task::Process`, a long-running tool with piped standard
streams under the same process-group rules as tasks, and
`ActivationContext::observe_documents`, called after every turn. The Editor now
installs a loaded file's editing session when the read completes instead of
when it is first drawn.

`plugins/language-server/tests/language_server.rs` drives the module through
the platform with the Editor and a scripted fake server: initialize
parameters, versions 1, 2, 3 and 4 across edits and Save As, close, unserved
text files, `exit` only after the answer to `shutdown` and a silent server
killed after its grace period; answers for a document moved by Save As, within
or across projects, reported as outdated; nested projects routed to their own
server in either opening order; a server request whose answer does not fit in
a full queue ending the connection; a server that closes its input while
keeping its output open stopped with the write error and its waiting request
ended once; a server without change support told only about opening and
closing; restart ending waiting requests and reopening the current text,
checked per process while the old one answers `shutdown` late; cancelled
answers dropped and answers to changed text reported as outdated; refusals for
unserved, starting and overloaded documents; server errors and unsupported
server requests; a missing program, a refused or silent `initialize` and
malformed output; a crash with its status and error line; and a server that
stops reading while 100 large edits arrive, which coalesces changes without
losing the latest text. `plugins/rust/tests/rust.rs` runs the real
rust-analyzer: document symbols follow unsaved edits before and after a
restart, nothing is saved, and after shutdown every process that ran in the
package folder has ended, with rust-analyzer itself reaped by the application.
The fixture workspace tests count actual server processes and verify
cross-package definitions, references and rename. An unsaved signature
change in the library produces a type error at its caller in another
package, and restoring the signature clears the error. Another test
closes and reopens it while a nested workspace and an excluded package stay
open. Headless and native UI tests are described in
[testing.md](testing.md#language-servers-in-ui-tests). `rust-analyzer` is a
build prerequisite. Coverage now includes `retrowork-language-server` and
`retrowork-rust`, excluding the fake server.

### Back and forward navigation

The Editor module keeps the history; every jump reaches it through
`open_source` or, for Go to Line, the same `ViewEvent::Jump`. Definition,
references, symbols, Problems, test results, Find File and the Projects tree
record nothing of their own. `plugins/editor/tests/history.rs` covers the
order of Back and Forward, the nearby and distant rule, the limit of 50,
closed, removed and unloaded files, a jump from a document that is not a
source and a jump completed after loading. A language server test checks that
a definition in a closed file leaves one place. The headless test
`back_and_forward_walk_the_history_by_keyboard_and_menu` operates both menu
items and shortcuts; the diagnostics and navigation scenario returns from a
definition and a listed result.

**Limits.** Places are line and column numbers: they do not follow later edits.
The history is not saved with the session. Moving the cursor by hand, by Find
or by switching tabs adds no place, and opening the settings files from the
Settings document does not either. A jump from a source that has not loaded
adds nothing, and Back or Forward pressed again before a reopened file has
loaded keeps no way back to it. A place whose file was removed from disk is
skipped with a message even while a tab still shows the file; the tab stays
open. Save As leaves earlier places at the old path. Back and Forward are not
in the editor's context menu.

### Find, Replace and Go to Line

The Editor module contributes an Edit menu with Find (Ctrl+F) and Replace
(Ctrl+H), and Go to Line (Ctrl+G) in the Go menu. Each command only asks the
workbench for a bar above the active source's editor (`FocusTarget::Find`,
`DocumentReplace`, `DocumentGoToLine`); Find and Go to Line are available for
every loaded source, Replace only for one with an editing session. While the
lines of a view such as Build Output have the keyboard, Find searches these.

- **Search.** `retrowork_platform::text_search::Pattern` (the engine of the
  `regex` crate) finds the matches for all options. The bar highlights them in
  the text, marks them along the scroll bar and selects the current one, which
  is the first from the caret on. In a regular expression `^` and `$` match at
  every line, and the replacement expands `$1` and `${name}`. Replace All
  builds the new text and exchanges the lines that differ.
- **In Selection.** What is selected over several lines can be searched alone.
  The bar offers it when it opens or while such a selection is there; Replace
  begins with it. It is tinted, follows edits, and is forgotten when the bar
  closes, so F3 goes through all of the text. The bar over the output of a
  program has no such button.
- **Query.** The bar opens with the text that is selected within one line, or
  else with the last search in any text, with its options. The selection is
  not taken when it is what the last search found. Up and Down in the field go
  through the last 50 searches of this run that were used: by Enter, a step, a
  replacement or closing the bar. Find Next (F3) and Find Previous (Shift+F3)
  go on with the last search from the selection, with or without the bar, and
  start over at the end. Before the first search they look for the selected
  text or the word at the caret.
- **Editing path.** The bar edits through the editor, which reports the edit
  to the document like typing: the document becomes modified, and one Replace
  All is one undo step. An invalid regular expression is reported in the bar
  (`Invalid regular expression: unclosed group`) and nothing is replaced.
- **Go to Line.** `line` or `line:column` counted from 1; the column counts
  characters. A value outside the document keeps the bar open and says which
  number is outside (`Line 99 is outside the document, which has 3 lines`).
- **Shared Ctrl+F.** Logs binds Ctrl+F to Focus Filter. A chord may now be bound
  to several commands; the one available when the key is pressed runs. Focus
  Filter is available while a log is active, Find while a source is.

**Limits.** A search lists at most 100,000 matches (the count then ends with
`+`, even when there are exactly that many) and highlights the 10,000 around
the current one; Replace All still replaces every match. Replace All refuses,
with a message in the bar and the text untouched, a result larger than 4 MiB,
the size of the largest source the editor opens, or larger than a document
that is over that already; so does a single Replace. Each is measured before
the text changes, and a capture referenced many times in a replacement is not
copied past the limit. A whole word is a match with no letter, digit or
underscore on either side, also when the query itself starts or ends with a
symbol, such as `C++`. Go to Line counts a carriage return in the middle of a
line or at the very end as a character and the one of a CRLF line break as
part of the break. The headless tests
`find_and_replace_search_the_source_by_keyboard_and_pointer`,
`the_last_search_goes_on_without_the_bar_and_in_other_files` and
`the_selected_lines_are_searched_and_replaced_alone` operate the menu items,
shortcuts, option toggles and buttons of the bar; the editor tests cover a
read-only source, and a test of the workbench that the text stays in its
place.

### Command palette

The core module registers Command Palette (View > Command Palette…,
Ctrl+Shift+P). The palette lists every registered command: first what the
menus offer, in menu order, as `Menu › Item`; then what context menus and the
toolbar run with other arguments; then what only a shortcut runs, and last the
commands nothing offers, both under their own names. Controls and shortcuts
that run a command with the same arguments share one entry. A command with
choices has one entry per choice, each available or not by its own arguments,
and one disabled entry when it has none. Entries stay distinct when two
choices share an id. The shortcut shown is the one bound
to the command with the entry's arguments. The log commands, including Clear
Filter, Reload Log and Summarize Levels, are unavailable while the active tab
is not a log, in the palette as in menus and on the toolbar.

Without a query the commands the user pinned come first, then the ones run
last from the palette, then the rest, and last the ones that cannot run now.
The highlighted row has buttons to pin the command (Alt+P), hide it (Alt+H),
put it on the toolbar (Alt+T) and change its shortcut (Alt+Enter). Hidden
commands are left out until the user opens their list with "N hidden" in the
footer and shows them again. Pinned, hidden and recent commands are kept with
the session. A command whose module is missing is not listed but not forgotten
either. The settings `palette.width` (400–2000, default 720), `palette.height`
(120–2000, default 480), `palette.position` (`top` or `middle`),
`palette.recent-commands` (0–50, default 8) and `palette.unavailable-commands`
(default true) apply at once; the palette always fits into the window.

Typing filters with Nucleo, the File Finder's matcher: letters in order, words
in any order, case sensitive only with capitals, matched against the path,
the registered name and the words its module gave the command
(`ActivationContext::command_keywords`), best first; these words count half. In
each word of a text that a query word touches it must match the first letter,
or three or more letters in a row, so `gtl` finds Go to Line but `rename` does
not find Open Generated Documentation. Among equal matches the ones used last
come first. The matched letters are drawn bold. Up and Down move the highlight; Enter or a
click closes the palette, gives the keyboard back to what had it, and runs the
entry, so editor commands act on the same selection and cursor and a command
that asks for the keyboard, such as Go to Line, still gets it. A command whose
availability rule refuses is shown muted with the reason; Enter or a click
leaves the palette open and says why in the status bar. Escape or a click
outside closes without running anything. A palette opened from the View menu
returns the keyboard to what had it before the menu opened, and one opened by
shortcut over a context menu closes that menu first.

**Limits.** Only registered commands are listed: the Menu key and Shift+F10
and the buttons inside views and dialogs are not commands. Arguments cannot be
typed, so a command that needs them is offered only with the arguments a
control or shortcut gives; without any it is listed as unavailable. A command
without an availability rule is listed as ready and reports a failure when
run, as from its menu. Only commands run from the palette count as recent. The
palette cannot be opened while another dialog is open, and like other dialogs
it ignores the window's close button until it is closed. The list is built
again on each frame while the palette is open, bounded by the number of
registered commands and choices.

The headless test `command_palette_runs_commands_by_keyboard_and_pointer`
opens a `main.rs`, opens the palette by shortcut and by menu, runs Toggle
Comment from a fuzzy query, closes it with Escape from the editor and from
the find field and checks that the keyboard comes back, opens it over the
editor's context menu, sees Copy refused with its reason by Enter and click
and Clear Filter refused by Enter because no log is active, copies and pastes
through the palette, moves the highlight with the arrow keys, runs rows by
pointer, hides and shows the bottom dock, runs Go to Line, and clicks the
search field, types a query without a match and closes by a click outside.
`command_palette_lists_every_registered_command` checks that the palette
lists every registered command.
`pinned_and_recent_commands_come_first_in_the_palette` and
`hidden_commands_leave_the_palette_until_they_are_shown_again` change the
palette by keyboard and pointer. Platform tests cover what is listed and how
queries match.

### Menus

The menu bar works with the keyboard: Alt and the underlined letter of a title
open its menu, the arrows go through items, submenus and the neighbouring
menus, Enter runs an item, and Escape gives the keyboard back. Lines separate
groups of items that belong together: the review commands are in Git > Review,
starting and attaching the debugger in the Debug menu, and going to a line in
the Go menu. The View menu has the panes and how things look; docks, the
places of panels, tabs and editor groups are in the Window menu. Undo, Redo,
Cut, Copy, Paste and Select All are in the Edit menu, with the keys that the
editor component handles itself. Commands with choices, such as Recent
Projects, Profile and Build Configuration, open a submenu. The steps of the
debugger, the commands of a review and what continues or aborts a merge are
shown only while they apply. The headless tests of `headless/menus.rs` open
menus by key, go from menu to menu and into a submenu, and take a change back
from the Edit menu.

### Context menus

Modules add existing commands to the context menu of a named context with
`ActivationContext::context_menu_item`: `MenuContext::Editor`,
`MenuContext::TreeNode(view)` or `MenuContext::ListRow(view)`. Items run the
command as a menu bar item does; nothing about a command is written again for
its menu item. The command's availability rule decides whether the item is
enabled, and a disabled item records the rule's reason. What has nothing to do
with the place is left out, such as Go to Definition in a file that no
language server analyses. Activation rejects an item whose command or view
belongs to a module that is not a declared dependency, an unknown view or
command, and an id used twice in a context. The workbench shows the menus in
the `PopupMenu` of the component library's `menu` module.

- **Contributions.** Projects: Open, Build, Run, Test and Close Project on its
  tree; Rerun Tests and Rerun Failed Tests on Test Results. Language Servers:
  the main Go and Code commands in the editor, after the Editor module's Cut,
  Copy and Paste, and Restart Language Server on its rows. Open is the new
  command `projects.open-item`, which opens the selected file or target source
  and is disabled for folders, packages and the project; double-click opens
  through the same code. Cut, Copy and Paste are the new commands
  `editor.cut`, `editor.copy` and `editor.paste`; they send the actions that
  Ctrl+X, Ctrl+C and Ctrl+V send. Copy also works in a read-only source, Cut
  and Paste do not. Restart Language Server is the new command
  `language-server.restart-server`: it restarts only the server selected in
  the Language Servers view, which now keeps its selection by server name and
  folder, and ends only that server's waiting requests; Tools > Restart
  Language Servers still restarts all of them.
- **The item under the pointer.** A right-click on a node or row selects it
  before the menu opens, so Build, Test or Close Project act on the clicked
  package or project, not on the one selected before. In the editor the
  component moves the cursor to the clicked place before the menu opens. A
  click inside the selection keeps the selection and its caret; the workbench
  then gives the chosen command the clicked place as the session's cursor
  while it runs, so Go and Code commands act on the word under the pointer
  and Cut and Copy on the selection.
- **Keyboard.** The Menu key and Shift+F10 open the menu of the editor while
  it has the keyboard, below the caret, and otherwise the menu of the item
  selected in the tree or list clicked last, below that item; this includes
  a Language Servers row. Up, Down and
  Enter choose an item; Escape and a click outside close the menu without
  running anything and give the keyboard back.
- **Observation.** The open menu is the element `context.<context>` and its
  items `context.<context>.<item>`, where the context is `editor`,
  `tree.<view>` or `list.<view>`. The editor's caret is the element
  `doc.caret`. The trace records `context_menu.opened`,
  `context_menu.closed` and each chosen item as `ui.activate`, and the
  control inventory lists every item and both keys.

**Limits.** Only docked tree and table views have context menus; log tables
and other document tables do not. The Menu key does nothing while the selected
item is scrolled out of view. A disabled item shows its reason beside its
title. Run keeps running the active run configuration's target when one is
chosen, whichever node was clicked. The items have no shortcuts of their own;
the component's Ctrl+X, Ctrl+C and Ctrl+V are unchanged.

A headless test runs a module's tree and list menus by pointer, Menu key,
Shift+F10, Up, Enter and Escape, checks a disabled item's reason and the
control inventory. An integration test of
the Language Servers module runs two servers, selects one row and restarts
it: only that server's restart count grows, and the other server's waiting
request is still answered.

### Line editing and bracket matching

The Editor module adds seven commands to the Edit menu (`editor.toggle-comment`,
`editor.indent`, `editor.outdent`, `editor.duplicate-line`,
`editor.move-line-up`, `editor.move-line-down`, `editor.delete-line`). A
command checks that the active source accepts edits (and, for Toggle Comment,
that the language has a known line-comment token) and queues a `LineCommand`;
the workbench applies it to the editor, so the edit reaches the document like
typing, and the document becomes modified.

- **Lines.** The commands act on the lines the selection touches; a selection
  ending at the start of a line leaves that line out. Indent and Outdent are
  the editor component's block commands (its `Indent` and `Outdent` actions),
  run on the selection without the line it only ends before. The others are computed by `platform::line_edit` as one replacement of a
  range of text: `Duplicate` selects the copy below, `MoveUp` and `MoveDown`
  swap the lines with their neighbour and keep the selection on them, and
  `Delete` puts the caret on the same column of the line that takes the place
  (the line above after the last one). An undo also brings back the caret or the
  selection from before the command. Moving past the first or last line, or
  commenting only blank lines, changes nothing and says why in the status bar.
- **Toggle Comment.** The token is `//` for Rust, taken from the document's
  language. Lines are commented at their shallowest common indentation, as
  `// text`, blank lines are skipped, and indentation is kept. When every
  non-blank line already starts with the token, the token and one space are
  removed. In a language that only has comments with an end, such as HTML, each
  line gets both ends. A caret or selection edge in a removed token moves to where the text
  closes up. A document of a language without comments, such as a patch, disables
  the command with the reason "This document's language has no known
  line-comment syntax"; a read-only source disables all seven.
- **Shortcuts.** They are the NetBeans ones. Alt+Shift+arrows were the
  editor component's select-by-word (Left, Right) and add-cursor (Up, Down)
  keys, so the workbench binds each module shortcut also in the code editor's
  key context, where it takes precedence; Ctrl+Shift+Left and Right still
  select by word. A line command acts on the main selection only.
- **Brackets and quotes in Rust.** The editor component's auto-close, step-over
  and smart indent are reused; only the Rust configuration is set. `(`, `[`,
  `{` and `"` insert their closer in code (not in strings or comments) when
  the next character is a closer, a separator, a blank or the end of the text;
  a typed closer steps over an inserted one. `'` is not paired because it
  begins lifetimes and labels. Enter keeps the line's indentation, adds a level
  after an opening bracket, and between `{` and `}` opens a middle line and
  leaves the closer on its own line.
- **Bracket matching.** The editor component has no bracket matching, so
  `platform::brackets::matching_bracket` scans the text for the bracket just
  before the cursor, or else the one just after it, and its partner. It skips
  line and nested block comments, strings, raw strings, character literals and
  lifetimes. The workbench fills the two brackets' backgrounds with a range
  decoration of the editor and reports the pair in the `doc.brackets` element
  as `line:column line:column` (opening, then closing), empty when there is
  none. The pair is looked for again when the cursor or the text changes.

**Limits.** Only `()`, `[]` and `{}` match, and only in Rust. A document over
1 MiB shows no match, and the text is copied for a search only when a bracket
is next to the cursor. Unbalanced code shows no match for the unbalanced
bracket. The line comment is the only comment form; there is no block comment
toggle, and a doc comment `///` counts as a comment, so toggling it leaves `/`. Outdent removes one whole level only from a line that starts with one,
and Indent also indents blank lines, as the editor component does. Line
commands use the main selection; extra cursors are left alone. A line break is
`\n` or `\r\n`, and a break a command adds is the first one the text uses. The
editor component itself adds only `\n`; Enter and Paste in a text with `\r\n` are
corrected as a part of the same step for Undo.
Alt+Shift+Left and Right no longer select by word. The shortcuts take the key even where the
command is unavailable (a read-only source), which then reports why in the
status bar.

The headless test
`line_commands_and_bracket_matching_work_by_keyboard_and_pointer` operates
every item of the menu with the pointer and every shortcut, on single lines
and on a selection, reads the text back after each step, undoes a three-line
comment with one Ctrl+Z, refuses Move Line Down on the last line, types Rust
with brackets, quotes, a lifetime and a character literal that holds a
bracket, and moves the cursor over brackets. Editor tests cover Toggle
Comment refused for a language without a line comment and every line
command refused in a read-only source.

### Editor separated from Projects

The source document factory, its file worker and watches, and the Save, Save
As, Save All and Reload from Disk commands moved from Projects into the new
`retrowork-editor` crate. Its public interface is the module ID, the
`projects.source` document kind, the four command IDs, the file-size limit and
`open_source(shell, path, line)`. Projects declares a dependency on the editor
module and uses only `open_source` for diagnostic and target navigation; it no
longer depends on `notify`.

The document kind and command IDs keep their earlier `projects.*` values, so
tabs and recovery drafts saved by an earlier build reopen in the editor, and
menu items and key bindings that name `projects.save` and the other commands
still work. An editor-only upgrade test restores such a tab and draft and saves
it.

Editing tests now run in applications without Projects: 24 integration tests
in `plugins/editor/tests/editor.rs` build a platform from the editor module
alone, and the headless Save All, Reload and recovery UI tests use only the
editor. The Projects tests keep diagnostic and target
navigation into the editor and check that Projects is rejected without it.
Coverage now includes `retrowork-editor`.

### Reload from Disk

File → Reload from Disk rereads an editable source using the existing bounded
file worker. Dirty files require explicit discard consent; clean files reload
directly. The tab and session identities remain stable. Successful reloads
replace the saved baseline. The new text goes into the editor as one edit that can
be undone, and the caret and the lines on the screen stay where they are in the
text. No new dependency was added.

The reusable discard contract now supports provider events as well as closing.
Its `DiscardRequest` remains bound to one document, revision and single-use
sequence. Cancellation, newer edits, busy work and superseded requests reject
consent. Events run with the owning provider's service access. A worker-loaded
replacement must still match the session's path and edit revision; reads that
fail or arrive after newer edits leave the buffer intact. Completion applies
even when another tab is active.

Reload is manual recovery; there is no conflict merge UI. Read-only viewers
cannot reload manually, and a file becoming read-only is reported without
replacing the editable buffer.

Manual clarity review covers reuse of the modal and the file worker, single-use
consent, provider-owned delivery, retained state on errors and stale read
rejection. Screenshot review caught a stale cancellation status after a
successful reload; completion now reports the reloaded path or read error, and
the integration and headless tests check the success message.

Local acceptance passed on 2026-11-19: formatting, strict Clippy, rustdoc and
246 workspace tests, including 26 headless UI tests. All 22 native workflows,
57 contributed controls passed. The separate
file-finder native workflow passed. Native tests
used XTEST on isolated Xvfb with llvmpipe rendering. The final reload screenshot
in `target/e2e/source-edit-save-and-close` was reviewed.

Line coverage is 94.09% (8,158 of 8,670 lines) across platform, Projects, Cargo,
Ninja, logs and log-stats; this does not measure the whole application. Evidence
is in `target/check.log`, `target/e2e/report.json`,
`target/file-finder-e2e/report.json` and `target/coverage/summary.txt`.
Performance tests remain suspended. No commits or pushes were made.

### Save All across projects

File → Save All and Ctrl+Alt+S save dirty, editable source documents across open
projects without changing the active tab. The action reuses each document's
save event and the existing bounded worker. It excludes clean, read-only and
loading documents and leaves outstanding writes alone. Later edits to a file
already saving require another save. It is not a multi-file transaction.

Admission failures, including concurrent Save As preparation or a full worker
queue, are reported without preventing attempts on the other documents. Write
failures retain dirty state and appear in Output with their path, even for a
background tab. Save also now uses the same captured document identity for its
availability check and execution.

Manual clarity review covers command routing, bounded queue reuse, independent
failure handling, UI-thread ownership and retained undo history.

Local acceptance passed on 2026-11-18: formatting, strict Clippy, rustdoc and
242 workspace tests, including 25 headless UI tests. All 22 native workflows,
56 contributed controls passed. The separate
file-finder native workflow also passed. Native
tests used XTEST on isolated Xvfb with llvmpipe rendering. The two-file save and
reopen screenshot was reviewed in `target/e2e/source-edit-save-and-close`.

Line coverage is 93.94% (7,953 of 8,466 lines) across platform, Projects, Cargo,
Ninja, logs and log-stats; this does not measure the whole application. Evidence
is in `target/check.log`, `target/e2e/report.json`,
`target/file-finder-e2e/report.json` and `target/coverage/summary.txt`.
Performance tests remain suspended. No commits or pushes were made.

### Save As to a new file

Editable sources offer File → Save As and Ctrl+Shift+S through GPUI's system
save dialog. Cancellation invokes no save command. Responses carry the
original document ID, so a tab change cannot redirect the save.
Ctrl+Shift+S is reserved for Save As; the optional log demo's Summarize action
now uses Ctrl+Shift+M. Duplicate shortcut rejection remains enforced.

The existing bounded source worker resolves the destination. The platform
reserves its resource key before publication and prevents closing that owner;
opening the reserved key activates the same document. A successful completion
changes the resource and title before delivering the saved session baseline.
Failed or stale completions cannot move another document or release its
reservation. The editor keeps its document ID, text entity and undo history.
Later edits remain dirty when an older snapshot finishes saving.

Save As opens a new file with exclusive creation, so a file that appears
after inspection is left intact. On Unix the editor requests owner-only
permissions. The new entry is visible while it is being written. If writing
or flushing fails, the editor reports the error and keeps the original tab
and edits. A partial new file may remain. The 4 MiB save limit still applies.
[Save As over an existing file](#save-as-over-an-existing-file) uses a
confirmation and the replacement path. Resource reservations compare normalized
keys.

Manual clarity review covers worker-only I/O, bounded admission, failed-save
ownership, stable document routing, exclusive file creation and reuse of
the existing system-picker and editor APIs.

Local acceptance passed on 2026-11-18: formatting, strict Clippy, rustdoc,
239 workspace tests (including 24 headless UI tests), 22 native UI scenarios,
all 54 contributed controls. The separate
file-finder native workflow also passed. Native
tests used XTEST input on an isolated Xvfb display with llvmpipe rendering;
screenshots, state snapshots and event evidence are retained in `target/e2e`
and `target/file-finder-e2e`.

Line coverage is 93.85% (7,873 of 8,389 lines) across platform, Projects, Cargo,
Ninja, logs and log-stats. This does not measure the whole application. Details
are in `target/coverage/summary.txt`; the full gate log is `target/check.log`.
Performance tests remain suspended. No commits or pushes were made.

### Save As over an existing file

When the chosen name holds a file, the source worker inspects it and the
workbench asks **Replace _name_?**, giving the full path. Only the Replace
button agrees. Cancel, Escape and Enter leave both files, the tab and the unsaved
edits as they were, and the status bar says `Replace cancelled`.

An agreed replacement stages the edit in the target directory and uses the
same replacement and metadata copy as Save. Unix preserves supported
ownership and permissions. Linux also preserves supported ACLs and extended
attributes. Staging skips individual updates the filesystem explicitly reports
as unsupported and continues copying the remaining metadata.
The document moves to the target after a successful write. Choosing the
document's own file asks the same question, which lets the user keep the
editor's text after recognizing an external change.

Refused without a question, with the reason in the status bar, the document's
status line and Output: symlinks, directories and other special files, files
that this user may not write or that have no write permission, and files open
in another document, including Log Explorer. Before asking and when reserving
the target, the shell compares captured file identities and normalized paths.
If those comparisons find no match, the Save As worker checks current
identities at the open tabs' backing paths before asking and after agreement.
This detects aliases of rotated logs even when the viewer still shows the
previous records. The worker reads metadata and leaves the viewer unchanged.
Logs opens and reloads the path the shell checked. For a hard-linked file that
is eligible for replacement, Save As replaces the selected name and keeps
the old contents at the other names. Ordinary Save still refuses hard links.

The worker compares available metadata and the descriptor's file identity.
Unix uses device and inode. Windows uses volume and file index when available.
When readable, the worker also streams and hashes the
entire file, including binary files and files larger than the 4 MiB editor
limit. A change detected at the final check prevents replacement. The
document stays at its old path with its edits and reports the conflict.

Limits:

- The final check runs immediately before ordinary replacement. An independent
  write after the check can still race the rename.
- Permission, invalid-input and I/O errors during metadata copying stop
  replacement and are reported with the system's reason. A target in a
  directory that cannot be written also fails after the answer.
- A writable target that cannot be read is checked by identity and metadata,
  or by metadata alone when no usable identity is available. Edits
  that leave the compared values unchanged can go undetected. After
  replacement, the watcher uses the published metadata to recognize the
  file it just saved. Ordinary Save and Reload still require read access.
- The GTK system save dialog asks about an existing file itself before it
  returns the name, and the desktop portal offers no way to turn that off, so
  RetroWork's question is a second one there.
- Recovered drafts are still saved to new files only.

### Discard confirmation

Closing a dirty document now opens the existing GPUI component dialog. Cancel,
Escape and Enter keep the edits; the Discard button closes without writing.
Exit and the window-close request confirm each dirty document individually.
Cancelling later in that sequence keeps the remaining documents open; earlier
explicit discards have already closed their documents.

The provider close hook now returns `CloseError`: unsaved edits carry an edit
revision, while blocked work cannot be discarded. The platform issues an opaque
single-use discard request bound to document identity and revision, rechecks the provider on
confirmation and rejects stale consent, including edits that have since been
saved or a save now in progress. Cancelled and superseded responses cannot be
replayed. Native providers use the same contract.

The modal, focus trap, backdrop and buttons are library components. The small
adapter supplies callbacks, semantic observations and the existing frame marker.
Manual clarity review covers ownership, stale responses, modal lifecycle,
single-document removal and sequential quit cancellation.
Local acceptance passed on 2026-11-18: formatting, strict Clippy, rustdoc,
233 workspace tests (including 23 headless interaction tests), all 22 native
XTEST workflows and 52/52 contributed controls. The separate file-finder workflow
also passed. The discard-dialog screenshot was visually reviewed.

Line coverage was 93.83% (7,537 of 8,033 lines) across platform, Projects, Cargo,
Ninja, logs and log-stats. Workbench, application, testkit and the file-finder
experiment are outside this measured scope. Evidence is in `target/check.log`,
`target/e2e/report.json`, `target/file-finder-e2e/report.json` and
`target/coverage/summary.txt`. The final full gate exited successfully; an
earlier run terminated with SIGTERM and was rerun, not accepted as passing.
Native tests used authenticated Xvfb `:97` with Mesa llvmpipe. Performance tests
remained suspended. No commits or pushes were made.

That slice did not change document paths or add recovery storage. Save As to a
new file is implemented above; crash recovery remains outstanding.

### Editable document sessions

Writable UTF-8 source files now support typing, undo/redo, dirty tab markers and
background Save through Ctrl+S or File → Save. The GPUI component owns text
editing and undo; immutable Rope snapshots feed a toolkit-independent
`DocumentSession`. Saved text and current edits are tracked separately, so an
older save cannot mark newer edits clean. Save completion never reloads the
editor or resets its selection/history. Initial read-only permission bits keep
the viewer read-only; Save also checks current permissions and filesystem access.

The existing source worker serializes reads and saves through its 16-job queue.
Each session admits one save at a time. A rejected/dropped request restores the
file handle and reports cancellation; failed saves retain edits and the old
baseline. Closure and normal Exit are rejected while changes remain unsaved or a
save is running. The same `can_close` hook is available to ordinary and typed
native providers. This initially required Save or undo; the discard-confirmation
slice above adds explicit consent to close without saving.

Linux replacement now preserves owner/group, permission bits, access ACLs and
extended attributes through rustix. It removes unwanted inherited attributes
from the temporary file and fails before publication if preservation fails.
Metadata buffers and aggregate attribute storage are bounded. The final check
also rejects detected identity/ctime changes. The check/rename interval still
cannot prevent every race with another process. Other platforms currently
reject replacement until their metadata implementation is supplied.

Reuse: Ropey is the same version already used by GPUI; there is no custom buffer,
undo engine or edit-event bus. Source edits use the existing typed native-event
transport, avoiding additions to the central view-event enum. The save action
originally remained in Projects alongside its source factory; it now belongs to
the Editor module.

Limits: there is no crash recovery, autosave, merge of
external changes or versioned multi-file editing yet. The 4 MiB file limit still applies to reading and saving;
oversized edits remain in memory and report a save error. Performance acceptance
is suspended. Normal close protection is not crash-recovery evidence.

Manual clarity review covers snapshot ownership, single-flight saves, admission
failure, worker lifetime, nonblocking completion delivery, metadata preservation,
close/quit protection and reuse of the component's actual edit events/history.
Local acceptance passed on 2026-11-18:

- Formatting, strict Clippy and rustdoc passed, including a final static check
  after the last source/documentation adjustments.
- All 231 workspace tests passed, including 23 headless interaction tests.
- All 22 native XTEST workflows passed; all 52 contributed controls were
  exercised. The editing workflow
  verified shortcut/menu Save, dirty close/quit refusal, undo/redo after Save
  and reopening the saved file. Its screenshots were visually reviewed.
- The separate file-finder native workflow passed.
- Line coverage was 94.04% (7,426 of 7,897 lines) across platform, Projects,
  Cargo, Ninja, logs and log-stats. Workbench, application, testkit and the
  file-finder experiment are outside this measured scope.

The full gate exited successfully. Evidence is in `target/check.log`,
`target/e2e/report.json`, `target/file-finder-e2e/report.json` and
`target/coverage/summary.txt`. Native tests used authenticated Xvfb `:97` and
Mesa llvmpipe; these are correctness checks, not performance measurements.
Performance tests remained suspended. No commits or pushes were made.

### Previous file-persistence slice

The first editing slice adds `platform::document_file::DocumentFile`: a bounded
UTF-8 snapshot with four operations (`open`, `path`, `text`, `save`). The existing
Projects source loader now uses it. Immutable `Arc<str>` snapshots cross the
worker/UI boundary without copying; the GPUI editor still owns its display state.
At that stage the application remained read-only; Save was only a platform
operation. The editable-session slice above supersedes that limitation.

Replacement uses the existing `tempfile` dependency. It preserves text bytes and
ordinary permissions, checks the baseline before replacement, and rejects known
conflicts, missing files, invalid/oversized contents, read-only files, symlink
replacement and Unix hard links. Ten filesystem contract tests cover these cases.
The baseline advances only on success; old snapshots remain valid.

That review identified metadata preservation, document ownership, serialized
background saves and dirty-close handling as prerequisites for editable files.
The editable-session slice above implements these. Recovery and directory
durability remain outstanding. The disk check and rename are not a
compare-and-swap against other processes.
The component's `set_value` clears undo and resets selection/scroll, so it now
runs only for initial content; save completions never reload the active buffer.
The component keeps text, history and view state together, so two views of one
file use two editors, of which only the one with the focus holds the history;
see [Editor groups](#editor-groups).

Manual clarity review covered the four-operation interface, immutable snapshot
ownership, worker-only I/O, failure ordering, byte limits, replacement semantics
and the existing loader's cancellation/lifetime handling. No new worker service,
custom editor buffer, undo engine or file-writing dependency was introduced.

Native validation exposed a separate capture race: pixels encoded frame 41 and
matched the preceding snapshot, but a subsequent snapshot advanced to frame 43.
Requiring both snapshots to agree rejected valid evidence during repainting.
Capture now requires the decoded marker to match the preceding snapshot exactly;
it does not require the UI to stop repainting afterward. Unmatched capture failures now preserve raw pixels, both
snapshots and traces, clearly separated from accepted checkpoints. The first
failed run is retained in `target/document-foundation-first-e2e`, the reproducer
in `target/document-frame-diagnostic`, and the passing focused regression in
`target/document-frame-fixed`.

The faster capture also exposed lost focus when a search input opened a source
document: focus still belonged to the input removed by the next layout, so the
next shortcut had no workbench key context. Document activation now restores
workbench focus before honoring explicit plugin focus requests. The headless
Enter-submission test now switches repeatedly between a filter and a source
using real key events. The failed native finder evidence is retained in
`target/document-focus-failure`.

The complete local gate passed on 2026-11-18 after both fixes (verified exit 0):

- **222 workspace tests**, including 22 headless tests and ten new filesystem tests.
- **21 native workflows**, **50/50 controls**.
- **One file-finder native workflow**.
- **94.24% line coverage** across platform, Projects, Cargo, Ninja, logs and
  log-stats (7,625 lines, 439 missed). The new file module measures **96.77%**
  (62 lines, two missed). Neither number measures the whole application.
- Formatting, strict Clippy, rustdoc and manual clarity review passed.

Final evidence is in `target/check.log`, `target/e2e/report.json`,
`target/file-finder-e2e/report.json` and `target/coverage/summary.txt`.
The run used authenticated isolated Xvfb with llvmpipe. Performance tests stayed
disabled. No commits or pushes were made; ktask remains idle.

### Previous accepted baseline

The file-finder experiment, since promoted to `plugins/file-finder`, was a separate
executable at this point. Its library choice and integration findings are recorded in
[decisions](decisions.md#file-finder).
The focused run passed nine correctness/lifecycle tests. Native interaction
evidence is separate from the normal application in `target/file-finder-e2e`;
the full gate passed with that experiment included on 2026-11-18 (exit 0).

The required local check is `bash scripts/check.sh`. It includes formatting,
strict Clippy, rustdoc, unit/integration/headless/source-rule tests, native XTEST
workflows and line coverage. Its evidence lives in `target/check.log`,
`target/e2e/report.json`, per-checkpoint images/snapshots/traces and
`target/coverage/summary.txt`. Performance workloads are excluded.

The complete local checks passed on 2026-11-18 using
`CARGO_BUILD_JOBS=2 bash scripts/check.sh` to limit link-job memory pressure:

- **212 unit/integration/headless/source-rule tests**, including 22 headless tests
  and nine file-finder correctness/lifecycle tests.
- **21 native XTEST workflows**, **50/50 contributed controls** exercised.
- **One additional file-finder native workflow** passed, with separate evidence in `target/file-finder-e2e`.
- **94.16% line coverage** over the stated six-crate scope: 7,586 lines, 443 missed.
- Formatting, strict Clippy and rustdoc passed.

The gate log reaches `check: passed`, both native reports record success, and
process exit 0 was verified. This run used an authenticated external Xvfb display
with Mesa llvmpipe, following the desktop-modifier interference documented in
[testing](testing.md). No performance test was run.

Inspected images show logical project groups, two open projects, a line-numbered
read-only editor and selected source text. Workbench checkpoints have matching
frame-tagged semantics and trace. System-picker images capture the external
portal window and do not carry the workbench frame marker. Earlier exploratory
runs are retained separately and are not the final evidence.

Manual clarity review covers service/registry ownership, shell event routing,
bounded task delivery, configuration publication and cancellation, project/task session
ownership, logical roots, the system-picker adapter and editor lifecycle. The
file-finder review covered library ownership off the UI thread, coalesced requests,
catalog generations, cancellation, candidate bounds, watcher errors and the
shared document-filter Enter event.
Source scanners and documentation lints complement that review; they do not
prove semantic clarity.

## Remaining limits

- Native plugins are statically linked and trusted. There is no hot-unload or
  panic-rollback contract. Process protocol 0 has no request cancellation or
  sandbox and cannot supply views.
- Refresh and launch configuration UI remain future features. Document IDs identify one live
  platform lifetime; provider IDs do not yet define refresh reconciliation.
- A dock cannot be dragged closed, and tabs cannot be rearranged or dragged
  between editor groups.
- Native UI tests exercise selected X11 workflows on Xwayland and Xvfb. They do not establish
  native Wayland, IME, accessibility, scaling or other-platform support. Declared
  observation checks cannot detect a renderer's undeclared interactive elements.
- Startup state loading remains synchronous; project discovery runs on a worker.
  A filesystem call
  already in progress cannot be forcibly cancelled; a timed-out shutdown write
  may finish later. State directories assume one live application owner.
- Settings have their defaults while modules activate. Only the active
  project's settings file applies; when the active project changes its file is
  read anew, so an invalid file applies nothing. Settings that need a restart
  cannot be set per project. The search field's text is not reported to
  automation.
- Line coverage measures platform (including line editing and bracket
  matching), Editor, Projects, Cargo, Ninja, Language
  Servers, Rust and the two log plugins, excluding the workbench, application,
  test kit and the fake language server.

See [refactoring review](refactoring-review.md) for the disposition of each finding
and the Cargo adapter decision.

## External file changes

One `notify` watcher (the library the file-finder experiment already uses) serves
all source documents in the Projects plugin. It watches each open file's parent
directory without recursion, so modification, deletion and atomic replacement by
rename are all seen. Events only set a flag on the affected document; the single
source worker rereads flagged files before its next job. Event handling is
therefore bounded by the number of open documents, not by the number of events,
and a lost-event error flags every document. A watch ends when its document is
dropped and the directory watch ends with its last file. A new watch starts
flagged, so a change made between loading and watching is noticed.

The worker records the document's baseline counter before it reads. The counter
advances when a save is delivered or a reload is installed. The UI applies the
result through `DocumentSession::observe`, which:

- ignores a result whose counter no longer matches (a save or reload overtook
  it) or that arrives while a save runs, and asks for a fresh read, so a stale
  look never replaces newer state;
- treats contents equal to the saved baseline as no change, which is how the
  echo of the document's own save is ignored;
- lets a clean document adopt different contents through the same path as
  Reload from Disk;
- keeps a document with unsaved edits and records `ExternalChange::Modified`,
  `Removed` or `Unreadable`, shown by the workbench as *Conflict: …* in the
  save state; a successful reload or save, or the file matching the baseline
  again, clears it. A clean document whose file was removed is not in conflict:
  its tab says so, and nothing else needs the user.

A queue overflow or watcher error flags every document and marks every watched
directory stale, since a removal event may have been lost. A removed or renamed
watched directory is marked stale too. The worker tries once a second to watch
stale directories again and, once it succeeds, rereads their files. Opening,
closing and recovering a directory watch all run under one lock, and each
directory counts its invalidations, so a recovery that raced with a second
removal leaves the directory stale and one that raced with the last close
registers nothing.
When Undo returns a conflicted document to its saved text, the document asks for
a fresh look, so the disk copy it had ignored is adopted. A conflict that ends
without a reload (the disk matches again) replaces its warning in the status bar.
The worker reads a batch of changed files and notifies the UI once per batch.

A pending manual reload or Save As defers the observation until it completes.
Read-only documents have no baseline: they show the file's current text and
report deletion or unreadable contents in their message.

Limits: a writer that truncates before writing can be seen empty first, and a
clean buffer then shows the empty text briefly before the final contents arrive.
Observations apply to background tabs as well as the active one. Unwatchable files (for example when the
system's inotify limit is reached) are reported in Output and not monitored.
