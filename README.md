# RetroWork

Performance testing is suspended until exclusive host access is available. `bash scripts/check.sh` runs all other gates; `cargo run --release -p retrowork-testkit --bin retrowork-perf` remains available for explicitly requested exclusive-host runs with unchanged budgets.

RetroWork is the start of a desktop IDE in Rust with a NetBeans-style
workbench: menus and a toolbar over a docked source tree, document tabs in
the centre, panels at the bottom and a status bar with the branch, the count of
problems, the last Cargo check and the place of the caret. The workbench is built on
a reusable application platform, and features arrive as plugins.

This repository holds the **foundation** and the first IDE workflow: the
platform, a GPUI workbench, a build-tool independent Projects module with a
Cargo and Ninja providers, log plugins, a declarative and an out-of-process plugin, a
demo application, and the test, coverage and performance gates. See [docs/architecture.md](docs/architecture.md).

The left dock has two panes: Projects, Files and Changes are tabs of the upper
one, and Outline is below them. The right dock is for what is read beside the
text, such as the documentation of the code at the caret. Drag a tab to put it
somewhere else: before another tab, into another dock, or to the edge where a
hidden dock will appear. The menu of a tab, Window > Move Panel and the
command palette (Ctrl+Shift+P) move it without the mouse. Tabs close with a
middle click, those of the bottom and the right dock also with their ×, and
the ⋯ button after them lists every view. All panes resize by dragging their
dividers. A table too wide for its dock stacks the cells of each row. View >
Outline (Ctrl+Alt+U) and in the Window menu Left Dock (Ctrl+B), Bottom Dock
(Ctrl+J) and Right Dock (Ctrl+Shift+B) hide and show their panes, and Reset
Layout (Ctrl+0) restores what the profile in use had at first. Sizes,
visibility, front views and the places of the tabs come back after a restart.
Tab rows that do not fit scroll with the mouse wheel.

The selector at the right end of the toolbar chooses a **profile**, the panels
and buttons for one kind of work: *Editing*, *Debug*, *Git* or *Search*.
*Debug* comes by itself with a debug session, with the values beside the text
and the step buttons on the toolbar, and goes away with it. Each profile keeps
what you change while it is in use. **View > Profile > New Profile** makes
your own from what is on screen. A right-click on the toolbar shows and hides
its groups of buttons, and **Add Button…** there puts any command on it. **New
Button Group…** makes a named group of your own buttons. The profile in use
shows it, and others when you choose it there. Drag its buttons to change their
order, and right-click one to remove it or to rename or delete the group.

Split Right (Ctrl+Alt+Shift+V) and Split Down (Ctrl+Alt+Shift+D), in the
Window menu and in a document tab's context menu, show the document in a
second editor group beside or below the first. Files open in the group with
the focus. Click a group or press Ctrl+Alt+Shift+O to move the focus; typing,
commands and the left views follow it. Drag the divider or use Window > Grow
Group and Shrink Group to resize the groups, and Close Group
(Ctrl+Alt+Shift+W) to move a group's tabs into the other. A file shown in both
groups has one text, save state and undo history, and each view keeps its own
caret and scrolling. The groups come back after a restart; Reset Layout leaves
one. Document tabs can be dragged too: along their row, into the other group,
or to the right or lower edge of the text, which opens a second group with
that document alone.

Ctrl+Tab goes back to the tab used before. Hold Ctrl and press Tab again to go
further back; a list shows the tabs in the order of their use. Ctrl+Page Down
and Ctrl+Page Up go to the tabs beside the current one, and with Shift they
move it. The button behind the tabs lists all of them. Closing a tab (Ctrl+W)
returns to the one used before it, and Ctrl+Alt+Shift+T opens it again where
you were. Close Others and Close All, in the File menu and the menu of a tab,
leave documents with unsaved edits open, and tabs that you pinned with Pin Tab
in the same menu. Pinned tabs stand before the others.

Current behavior and acceptance evidence: [status](docs/status.md).
Refactoring decisions: [foundation review](docs/refactoring-review.md).

Licensed under Apache-2.0 ([LICENSE](LICENSE)).

## Screenshot

![RetroWork with the project tree and outline, selected Rust code in metrics.rs, Cargo test results and a Codex review in the Comments panel](docs/screenshots/rust-workbench.png)

## Requirements

Checked on Fedora 45, x86_64, in a COSMIC Wayland session (see
[Platform support](#platform-support)).

- Rust 1.100.0 to build RetroWork. With [rustup](https://rustup.rs), the first
  `cargo` command in the checkout installs it beside your other toolchains, with
  the components and targets that `rust-toolchain.toml` names. Without rustup, provide
  Rust 1.100 or newer with `rustfmt`, `clippy` and `rust-analyzer`.
- `rust-analyzer` in the toolchain of every Rust project that you open
  (`rustup component add rust-analyzer`). The tested version is 1.100.0.
- GDB 15 or later with its Python support, to debug. The toolchain's `rust-gdb` starts
  it. The checks use GDB 18.1. The versions of Ubuntu 24.04 (15.1), Debian 13 (16.3) and
  AlmaLinux 9 (17.2) have been tried as well.
  Python 3 runs the scripted adapter tests.
- ACL tools (`setfacl`) for metadata-preservation tests, Ninja (used by the second provider and its tests), a C toolchain, `pkg-config`, and development files for libxcb, libxkbcommon,
  libxkbcommon-x11, wayland, freetype and fontconfig.
- Git (tested with 2.56.1) for repository actions and tests.
- A Vulkan driver. A GPU is not required: Mesa lavapipe renders in software.
- For the gate's UI tests: Xvfb. `scripts/check.sh` starts four private displays
  for the parallel native workers. Run directly, UI and performance tests need a Wayland session
  with `Xwayland` installed (each run starts a private nested X server), or
  `RETROWORK_E2E_DISPLAY` pointing at an X display with XTEST.
- For Test with Coverage and the development coverage gate, install
  `cargo-llvm-cov` 0.9 with `cargo install cargo-llvm-cov --locked --version '^0.9'`
  and add `llvm-tools-preview` with `rustup component add llvm-tools-preview`
  for the Rust toolchain that runs the tests. The gate also needs `cargo-nextest`:
  `cargo install cargo-nextest --locked`.

`bash scripts/prereqs.sh build` reports exactly what is missing and installs nothing.

Fedora:

```sh
sudo dnf install gcc ninja-build acl pkgconf-pkg-config libxcb-devel libxkbcommon-devel \
    libxkbcommon-x11-devel wayland-devel freetype-devel fontconfig-devel \
    mesa-vulkan-drivers xorg-x11-server-Xwayland xorg-x11-server-Xvfb
```

## Rust MVP workflow

1. Start RetroWork from the application menu, run `retrowork` if it's on your
   PATH, or use `cargo run` from a checkout. Choose **File > Open Folder**
   (`Ctrl+O`) and select the directory with the workspace's root `Cargo.toml`.
   Cargo resolves the members and targets.
2. Press **Ctrl+P** to find a file by name or path. The list starts with the
   files you used last, and `reader:42` opens line 42 of the match. Press
   **F12** on a symbol to open its definition, including in another workspace
   crate.
   Use **Ctrl+Space** for completion and press **Enter** on a suggestion.
   To extract a function, select its source before requesting a code action.
   Use **F2** to preview and apply a symbol rename across files. **Code >
   Undo Language Edit** restores the preceding multi-file edit while the
   affected revisions still match.
3. Format the source with **Alt+Shift+F**. Select a project, package or
   target in Projects and use **Run > Build**, **Run > Run** or **Run > Test**.
   Use **Run > Edit Configurations** to manage named build, run and test settings.
   **Run > Test at Cursor** targets a recognized test. Accept the save prompt
   to test the current editor revisions. Build in Output shows compiler and
   test output. Open compiler diagnostics through Problems and use **Run >
   Rerun Tests** after repairing a failure.
4. Select a Cargo binary or example, click beside a source line's number and
   choose **Debug > Start Debugging** (`Ctrl+F5`). Check for the verified
   breakpoint and execution line when the program stops. Use **Shift+F2** to
   end the debug session.
5. Use **Ctrl+Shift+F** to search project text. Open the file from a matching
   line. In a Git worktree, use **Ctrl+Alt+G** and click a changed file to
   review it. Check the files for the commit in Changes, enter a message and
   click **Commit**.
6. Exit normally and reopen RetroWork to recover the saved project and
   source tabs. After an interruption, choose **Restore** when offered
   and save the recovered draft. Open **Project > Project Health** to
   diagnose invalid manifests, missing tools or failed servers. Repair the
   manifest or restore the tool in the project's toolchain, then use the
   reported Reload or Restart action.

**Files** shows the folders of each open project as they are on disk, and
**Projects** shows its packages, targets and modules. The colour of a name and
the letter at the end of its row tell its state in Git. A mark before the
letter shows errors and warnings, also on the folders above.

| In a tree | Use |
|---|---|
| Look at a file, in a tab that the next one takes over | A click, or Space |
| Open a file to work in it | A double-click, or Enter |
| Keep the tab of a file you look at | Edit it, or double-click its tab |
| Move, open and close folders | The arrow keys, Page Up, Page Down, Home, End |
| Find a row | Type a part of its name |
| Rename, delete, or copy the path of a file or folder | F2, Delete, Ctrl+C |
| Move a file or folder | Drag it onto a folder, or Move… in its menu |
| Go back to the editor | Escape |
| Find the file of the editor in the tree | Alt+F1 |

While you type a name, the tree shows only the rows that have it and those that
lead there, also from closed folders. The arrow keys go from match to match.
Enter opens the row, and Escape shows all rows again with that one selected.
Files leaves out what Git ignores, unless you opened its folder.

The buttons beside the tabs create a file or folder in the selected folder,
find the file of the editor and close all folders. A new name can lead through
new folders, such as `parser/tokens.rs`. Delete moves the file or folder to
the trash of the desktop after a question. Open editors stay with a file that
you rename or move, or whose folder you do, with unsaved text and undo, and so do
breakpoints. A right-click shows everything else.

Rename (`F2`) on a Rust module, or on its file or folder, also changes the `mod`
line and the paths that lead through the module, and takes the folder of its child
modules along. *Refactoring* shows these changes before they are made, and Code >
Undo Language Edit takes all of them back. This needs an open source file of the
same project. Without one, the question for the name says that the code stays as it
is. Moving a module into another folder does not change the code either.

Projects, Files and Changes follow the active file. When you open a file,
switch tabs, jump to a definition or problem, or go Back or Forward, the view
in front opens the branches above that file, selects its row and scrolls to it.
That includes modules that the build configuration turns off and, in Projects,
the main source file of a dependency. A view you switch to shows the current
file at once, wherever you had scrolled that view. When a view has no row for
the file, such as a clean file in Changes, it selects nothing. A row you click
stays selected until a file comes to the front again or you decide on a code
action, whether you apply or cancel it. Following moves only the highlight:
Build, Run, Test and Commit keep applying to the row you last clicked, which
the *Run Configuration* selector names in its *Selection* choice. Commands that work
on a file, such as **Rename**, use the highlighted row. Clicking the tab
of a source file puts the cursor in its editor.

Local builds and tests use Cargo, including its dependency resolution, build
scripts and procedural macros. rust-analyzer can also run project code during
analysis when enabled through the Rust project policy and confirmed for that
workspace. The debugger handles one local session at a time. See
[MVP support and limits](docs/status.md#rust-mvp-support).

The active Rust editor uses rust-analyzer to color types, traits, functions,
macros, mutable bindings, lifetimes and unsafe operations in every theme. What a
format string inserts, such as `{name}`, stands out from the text around it, so a
placeholder that is not recognized is easy to see. Tree-sitter supplies syntax
colors while analysis is pending or unavailable.
Switch off **Semantic Highlighting** in **File > Settings** to use syntax colors
alone. The editor
status line reports when semantic highlighting reaches its file or token limit.

When the caret rests on a name, the places where the file mentions it get a light
background and marks along the scroll bar. Places that change its value stand out
more. **Mark Occurrences** in **File > Settings** switches this off.

The line above a text says where you are: the project, the folders and the file, and
then the code around the caret, such as an `impl` and a function in it. A click on a
folder shows it in Files. A click on a piece of code lists what stands beside it, such
as the other functions of the same `impl`, and goes to the one you choose. **View >
Source Text > Breadcrumbs** hides the line. The title of the window names the file and
its project. The tooltip of a tab shows the whole path below the name of its
project, and its menu copies the path.

The other files of a project have syntax colors too: TOML (also `Cargo.lock`),
YAML, JSON, Markdown, HTML, XML, shell scripts, makefiles, Dockerfiles and
patches. They are recognized by name, by extension or, for scripts, by a first
line such as `#!/bin/sh`. The status bar names the type.

Place the cursor on a Rust macro call and choose **Code > Expand Macro**
(Ctrl+Alt+M) to see rust-analyzer's recursive expansion in a read-only Rust tab.
The title names the macro and the source location. Editing or closing the
source marks the snapshot stale. Expansion tabs cannot be saved, found with
**Find File**, or reopened after restart. Run the command again from the source
for a fresh snapshot. Procedural macro expansion follows the workspace's Rust
project policy. The action reports when rust-analyzer cannot expand the call.
When rust-analyzer reports expansion errors, a read-only plain-text report
tab shows the full reply, including any partial Rust and diagnostics.

**Run > Test with Coverage** measures the selected Cargo workspace, package or
target, or the test configuration that is chosen beside Test. Open a file from the
Coverage dock to see its measured lines in the gutter: the number of a covered
line is green, and that of an uncovered line is red.
**Next Uncovered Line** (Alt+Shift+F8) and **Previous Uncovered Line**
(Alt+Shift+F7) in Run go from one block of uncovered lines to another in that
file, and in a review from one uncovered change to another. Lines without
coverage instrumentation have no coverage mark. The marks stay with their lines
while you edit. A line that you change loses its mark until the next run, and
undo brings it back. The dock calls an edited file stale, because its numbers
are about the text that was measured. **Run > Clear Coverage** removes the
active project's report. Reports last for the open project session. Build
Output shows failures and any missing-tool instructions.

**Run > Tests of This Line** (Alt+Shift+F5) lists the tests that run the line at
the caret, or the selected lines, in an editor and in a review. The first time it
builds the tests of the package with coverage and then runs each of them by itself,
which can take some minutes. The list grows meanwhile, and the tests in the modules
of the open file run first. After that it follows the caret at once. Tests that run
the least code stand at the top, because they tell most about the line. Enter or
a double click opens a test, and **Run Tests of This Line** (Ctrl+Alt+V) runs them.
A click on **Look in the packages that use it** adds the tests of other packages.
While you edit, the list goes on telling which tests ran the code at that place.
**Look again** brings it up to date. No test runs again without that.

## Git status and change review

Git > Changes (Ctrl+Alt+G) lists the changed files of each worktree. A
checked file goes into the next commit, and a dash means that only a part of
it does. A click or Space changes that, for one file or for the whole
worktree. A click on a file shows it in the review, and the arrow keys take
the review along from file to file. The branch or detached commit of the
active project is in the status bar.

Git > Review Changes (Ctrl+Alt+E), its toolbar button or a click on a file in
Changes opens the review. It shows all changed files of a worktree in
one tab, with the old text beside the working file. The working side is the
file itself in its ordinary editor. Type in it, and the changes follow at
once. Undo, completion, diagnostics and navigation work as in the file's own
tab, and Go to Definition stays in the review when the review shows the file.

| To | Use |
|---|---|
| Go to the next or previous change | Ctrl+Alt+J, Ctrl+Alt+K |
| Go to the next or previous file | Ctrl+Alt+Page Down, Ctrl+Alt+Page Up |
| Collapse the file at the caret, or expand it | The arrow in its header, or Ctrl+Alt+X |
| Stage or unstage a change | Its check box, or Ctrl+Alt+A at the caret |
| Undo a change | Its arrow button, or Ctrl+Alt+R at the caret |
| Show who uses the function at the caret, or leave that | Ctrl+F12 |
| Go from code that moved to where it was, or is now | The arrow beside it, or Ctrl+Alt+Shift+M |
| Test what changed | The flask in the toolbar, or Alt+Shift+F6 |
| List the tests that run the line at the caret, and run them | Alt+Shift+F5, Ctrl+Alt+V |
| Find out which changes the tests run | The shield in the toolbar |
| Go to the next or previous change that no test runs, or that none notices | Alt+Shift+F8, Alt+Shift+F7 |
| Stage, open or discard a whole file | The buttons in its header |
| Compare with the last commit, with what is staged or with another branch | The list in the toolbar |
| Go through the commits of a branch one by one | Ctrl+Alt+N, Ctrl+Alt+Shift+N |
| Show the texts in one column, show all unchanged lines, or leave out changes in white space | The other toolbar buttons |

The choice between two columns and one holds for all reviews.

Git > Review has these commands too while a review is in front. With lines
selected, Ctrl+Alt+A and Ctrl+Alt+R act on those lines only.
An undone change is an edit, so Ctrl+Z brings it back. Staging saves the file
first, exactly as it is. Discarding a new file deletes it and asks before.
The arrow at the end of a row in Changes discards the file as a whole, with what
is staged of it, and asks before. A file that you deleted comes back as you staged it.

A row stands for unchanged lines that are out of view, and names the function and
the type that the next change is in. A click shows the lines.

The files come in the order to read them. A package is listed before those that
are built with it, then come the tests, then what is not built, such as
documents, and at last lock files.

When three or more changes make the same edit, such as a new name, the review
shows the first one with their number beside it, for example **×12**. The
others are in rows that tell what they do, and a click shows them. Staging the
first one includes those that are still hidden. A new number, sign or
indentation is never hidden, because its effect depends on the line.

Code that only moved is not red and green but purple where it was and blue
where it is now, also if it went to another file or got another indentation. An
arrow beside it leads to the same line in the other place. What you edited on the
way is marked in it, and the toolbar counts the lines that moved.

The **¶** in the toolbar leaves out the changes that are only in the white space
of a line, such as another indentation, and marks the words of the others. A file
that has nothing else says so in its header. The check box of a change then
stages only what you see, and that of a file still stages all of it. The review
remembers this choice (**Ignore White Space** in the settings).

A changed function may break code that nobody touched. Put the caret in it and
choose Go > Show Uses in Review (Ctrl+F12). The review then also shows the
calls in files without changes, and Ctrl+Alt+J goes through them like through
the changes. Edit them in place. A method that implements a trait of the
project has the calls through that trait too, and the method of a trait has its
implementations. For a type, a field or a selected name the review shows where
that is mentioned. The same key inside a caller goes one step further up, and
for the same function a second time, or the **×** in the toolbar, it leaves
only the changes. Files that Git ignores and those outside the worktree are
only counted.

The flask in the toolbar, or Run > Test Changes (Alt+Shift+F6), runs only the
tests that can run something of the change. These are the tests of the packages
with changed files and of all packages that are built with them. A changed test
leads only to its own package. The command also works while you write code
without a review. It then takes the files that are not committed. A new lock
file or workspace manifest can change every package, so all of them are tested.

The shield beside it, Run > Test Changes with Coverage, also measures which
lines these tests run. After that a green bar beside a changed line tells that
a test runs it, and a red one that none does. The toolbar counts the lines, and
a click there goes to the next change that no test runs, in any of the files. A
line without a bar has no code of its own or changed after the tests ran. Add a
test, measure again, and the red bars go away.

A line that a test runs can still be wrong without a test that notices. The
crossed-out flask, Run > Find Changes That No Test Notices, finds that out. It
takes back one change after the other and runs the tests without it. This
happens beside your files, which stay as they are, and unsaved edits count. A
red mark beside a change then tells that all tests pass without it, so none of
them checks it. A green one names the tests that fail, or tells that they crash.
If the code does not build without a change, those that belong to it are taken
back as well. Changes of comments, of imports and of the tests themselves are
left out. The toolbar counts the red marks, and a click there goes to the next
one. The tests have to pass with all changes first. If one fails, the status bar
names it. They run once for each change, so this takes a while. Go on working
meanwhile, or stop it with the same button.

The tests run on their own then: nothing that they or the build write gets into
the project, all other files are read-only, and they reach neither the network
nor your other programs. What you save meanwhile does not count. This works for
changed Rust files, not for new ones, and needs Linux with user namespaces,
util-linux 2.39 and a build folder inside of the project.

To review a whole branch, choose the main branch in the list of the toolbar.
The review then has everything that changed since your branch left it: its
commits, what is staged or saved, and what you just typed. It starts that way
when nothing is left to commit. **Another branch or commit…** in that list, or
Git > Compare With…, finds any branch, tag or commit by its name, id or
message. It also takes a revision such as `HEAD~3`. The review remembers your
choice for each branch.

To read a branch in the order in which it was written, press Ctrl+Alt+N. The
review then shows only what the first commit changed, and each press goes on to
the next one. Ctrl+Alt+Shift+N goes back. The files stay the present ones, so
you can edit them right there. A line that a later commit changed again belongs
to that commit, and what the first one took out stays with the first one. The
list of the toolbar has the commits too, and **Only This Commit** in the dialog
shows any other one. A change that you mark there is marked in the review of the
whole branch as well. Once you have marked all commits, hardly anything is left
there: what a merge changed by itself, or a file without text that two commits
changed.

A check mark means there that you reviewed a change, and nothing is staged.
Ctrl+Alt+A sets it at the caret and goes on to the next change that you have
not reviewed. A file collapses once all of it is reviewed. The toolbar counts
these files, and its eye button hides everything that you reviewed. The files
are listed with the same marks in Changes, below those that you can commit.
The marks remember the text that you saw, for each branch. They are still
there after a restart, an amended commit or a rebase, and a line that changes
later is open again.

Enter a message above the list and choose Commit, or press Ctrl+Enter. Git >
Commit… (Ctrl+K) goes to the message from anywhere. Enter starts another line. A file is saved when you check it. Git makes the commit
from the checked files with your configured identity, hooks and signing.
Failures appear in Output and keep the message for another try. Amend adds the
checked files to the last commit and replaces its message. Git > Undo Last Commit
takes a commit back: its changes are checked files again, and its message returns to
the field. It asks first if the remote branch has that commit.

Git > Blame (Ctrl+Alt+H) opens a pane on the right that tells who last
changed the line of the caret, when, and in which commit, with its message.
While it is open it follows the caret, also in unsaved text. The buttons beside
its tab review that commit, copy its id, and list all commits that changed the
line.

Git > History (Ctrl+Alt+Y) lists the commits of the branch below the editor.
Beside the list are the message of the selected one and the files that it
changed. Enter reviews the commit: the files open as they are now without what it
changed, so you can go on working in them. A click on a file goes to its changes.
The field above the list finds commits by words of the message, by author or by
id, and Ctrl+F in the list leads to it. The list beside it shows another branch.
The context menu of a commit has these commands, too:

| To | Use |
|---|---|
| Compare all files with that state | Compare With This Commit |
| Start a branch there | New Branch Here… |
| Take a commit of another branch over into yours | Cherry-Pick This Commit |
| Take back what a commit changed, with a new commit | Revert This Commit |
| Take the last commit back | Undo This Commit |
| Get its id | Copy Commit Id (Ctrl+C) |

A commit that does not fit stops at conflicts, which you resolve in the review as
those of a merge.

Git > File History lists only the commits that changed the file in front, also
under an older name. The context menus of the project trees have it for files and
folders. Line History in the editor's context menu does the same for the selected
lines or the line of the caret, through all edits above them. Both show the
changed lines, too, which may be gone from the present file.
[Limits of Git status and the review](docs/architecture.md#git-status)

## Comments on code

A comment belongs to one or more lines of a file. It is kept outside the code
and is never committed. Put the caret on a line or select lines, in a tab or
in the review, and choose Edit > Add Comment to Lines (Ctrl+Alt+C). The editor
only tints the lines, marks them along its scroll bar and has an icon beside
the first one. What was said is in the Comments pane on the right, which a
click on the icon or View > Comments (Ctrl+Alt+Shift+C) opens too. In a review and
in Git > Changes, each file tells how many open comments it has. A click on the number
in the header of a file goes to the first of them.

| To | Use |
|---|---|
| Save what you wrote | Ctrl+Enter |
| Return to the editor and keep the text for later | Escape |
| Reply | Ctrl+Alt+C on a line with a comment, or the button of its card |
| Go to the next or previous comment in the file | Alt+F9, Alt+Shift+F9 |
| Go to the lines of a comment | Its first line |
| Settle a comment, or open it again | Ctrl+Alt+Enter on its lines, or the button of its card |
| See the comments on all files, or the settled ones | The controls above the list |
| Ask the assistant, and get the answer as a reply | Ctrl+Shift+Enter instead of Ctrl+Enter, or the buttons of the card, such as Ask Claude |
| Have the assistant comment on your changes | Review with Claude… above the list, or Have Assistant Review Changes… in the Git menu, while a review is in front |
| Have the assistant comment on code that you choose | Review with Claude… above the list, or Have Assistant Review Code… in the Tools menu, the editor's context menu or that of the project trees |
| Take the listed comments along as Markdown | Copy Listed Comments in the command palette |

The text of a comment is Markdown. A link such as `[the loop](src/main.rs:12)`
goes to that line of the repository, and a web address opens in the browser.

Comments follow their lines through every edit, also when lines are moved,
and return with lines that come back. After another program changed the file,
for example with a pull or on another branch, they are found again by the
text of the lines and what is around them. A card shows the code that the
comment was made on when the file has other code now. A comment whose lines
are gone stays in the list, and its Attach button moves it to the lines at the
caret.

All branches and worktrees of a repository share their comments. They are in
the folder `comments` of the state directory, one file for each comment, and
other programs can read them, add some and reply.
[Format of the comment files](docs/plugins.md#comment-files)

[The assistant](#choose-an-assistant) answers when you ask. It gets the code around
the comment, the changes in the review or the code that you choose, with the
comments on these files. It may read the other files of the repository, and cannot
change or run anything. While it works, the pane tells how far it is, and Stop
ends it. It is told which comments you resolved or answered, so that it does not
make them again.

**Choose what is reviewed.** The dialog that opens has the changes of the review in
front, the selected lines, the file, its module, the folders around it and the whole
project. Type to find any other file or folder. Each entry tells how much text it
has, or about what its review is worth with Claude. The assistant gets the files in
parts of about 100 KB, three at the same time. After a failure, such as a used up
limit, Ask Again goes on with the parts that are left. The assistant gets only files
with code: not what Git ignores, hidden and generated files, dependencies, and files
of more than 300 KB. A file without code is reviewed if you choose it itself.

**Choose what it looks for.** Below the list are the topics: mistakes, concurrency,
performance, names, structure, idiom and nitpicks. All but the nitpicks are on at
first. *Also look for* takes your own words, such as `magic numbers`. The topics are
kept for all reviews, and your words for each repository. The assistant also gets
what the compiler and the linter found in these files, so that it does not say the
same.

A file gets up to 20 remarks. If there is more to say, the most important ones are
kept. The pane lists them by line, and each card names its topic. A review of a
large project can bring hundreds of cards.

**See what it did.** The result stays above the list until you dismiss it. It says
which model read how many files and lines, for which topics, and what was left out.
A review does not repeat earlier remarks. When there are some, the result counts
them, and *Review from Scratch* reviews again as if there were none.

Remarks on critical mistakes, which destroy data, open a security hole or make the
program crash in ordinary use, are red in the editor. In All Files they come
first.

### Comments that come by themselves

The assistant can also comment on the functions that you change, without being asked.
The button *Unasked comments* at the top of Comments says how far down the topics it
goes. Each step contains those before it: *Off*, *Critical mistakes*, *All mistakes*, and
then *Up to* concurrency and performance, names and structure, idiom, or nitpicks. It is
off until you choose something else. The setting is `unasked-comments` in `[assistant]`.

After you changed a function, saved its file and left the function, Clippy looks at it and
one model reads it. A second model gets what the first one noticed, with what the compiler
and Clippy found, also in Clippy's groups `pedantic` and `nursery`. Only what it confirms
and no tool has found becomes a comment. That takes from some seconds to a minute,
depending on how long Clippy needs. A function gets one comment at a time, the most
important one. No pane opens for it, and the keyboard stays where it is.

- The comment has a mark beside its line, and the number at the icon of the assistant in
  the status bar tells how many you have not read. A comment is read when it was in view
  in Comments, or when you clicked its mark. *Show Unread Comments* in the menu of the
  icon leads to them. While five are unread, the assistant reads no more functions.
- *Dismiss* puts a comment away, and nothing of its topic is said about that line again.
  The ten that you dismissed last show the second model what you do not want.
- When you change the lines and the comment does not hold any more, it is resolved, and
  says so.

This needs a Cargo project that may run its code, because Clippy does. While a package
does not compile, its functions wait. Comments tells when the assistant cannot comment,
and why. Code > Have Assistant Check Function has the function at the caret read at once,
for mistakes at least, and makes comments of all that holds. Clippy looks at it first, so
this command needs such a project, too, and a function that you have not saved yet is read
as soon as you save it.

With Claude, `haiku` reads and `sonnet` confirms at first, and `gpt-6.2-sol` does both
with Codex. A server does both with the model in `model`. `reading-model` and
`confirming-model` in `[assistant]` name others.

## Choose an assistant

RetroWork works without a language model, and sends nothing anywhere until you
choose one. An assistant can answer [comments](#comments-on-code), review changes
and code, [comment by itself](#comments-that-come-by-themselves) on what you change,
propose fields and values, and write tests. It never changes your files.

Choose one with a click in the Suggestions pane (`Ctrl+Alt+I`), or in **File >
Settings…**:

| `provider` in `[assistant]` | Who answers | What that needs |
| --- | --- | --- |
| `claude` | Claude of Anthropic | The program `claude`, with your login |
| `codex` | The models of OpenAI | The program `codex`, with your login |
| `server` | Any model with OpenAI's interface for chats, on your machine or elsewhere | The program `curl`, and the address in `server` |

Claude and Codex use the subscription that you logged in with, so your questions
count towards its limits. For Claude, comments, reviews and written tests also tell
what the answers are worth at the prices of its API.

A server on your machine keeps your code there. The address is that of Ollama
unless you set another one, such as `http://localhost:1234/v1` for LM Studio. A
question can have some thousand tokens, and a review many more, but Ollama gives
its models room for only 4096 on most machines. Start it with a larger
`OLLAMA_CONTEXT_LENGTH`, such as 32768. The panes say so when a model could not
read everything. If a server wants a key, `server-key` names the environment
variable that has it. The key itself does not belong in the settings.

`model` names the model for comments, reviews and tests, `quick-model` the one for
fields and values, and `reading-model` and `confirming-model` the two for
[functions that you change](#comments-that-come-by-themselves). Without them RetroWork
takes one that is right for most, or the only one of a server. If `model` names one of a
server, that also reads and confirms functions until you name others. Each can be of
another provider:

```toml
[assistant]
provider = "claude"
quick-model = "server:qwen3.5:4b"
```

**Hidden files stay closed** to every assistant, because some, such as `.env`,
hold secrets. These are all files and folders whose names start with a dot. They
are neither read nor sent, also when they are among the changes of a review. If the
assistant needs one, list its path from the folder of the project:

```toml
[assistant]
hidden-files = [".cargo/config.toml", ".github"]
```

A folder stands for the files in it, but not for hidden ones in there.

### See what the assistant does

Once you have chosen an assistant, the status bar has an icon for it. The icon turns
while a model works for you, whether on a comment, a review, a suggestion or a test,
and its tooltip says what for and who answers. After a failure it has a red mark until
the error was on your screen. A click on the marked icon goes to it.

A click opens *Assistant* in the Output pane. It lists the last 200 requests, each with
its time, what it was for, the model, how long it took and what it is worth if the model
tells that. Below that are the instructions and the question as they were sent, and the
answer or the error. Of each text the first 256 KB are kept. The list is only in memory
and is gone when you close RetroWork.

A right-click on the icon offers **Stop**, which ends all that models do for you now, and
**Assistant Settings…**. The command palette has the same.

## Switch branches and sync with remotes

Open the Git menu or click the branch indicator for the active project.

**Switch Branch** (Ctrl+Alt+B) lists the branches with their last commits. Those
that you left last come first, so Enter goes back to the one before. Type a part of
a name to find another one. A remote branch leads to the one here that follows it,
which Git makes if there is none. If no branch has the name that you typed, Enter
offers to make it. **New Branch** (Ctrl+Alt+Shift+B) asks for a name right away. The
new branch starts at the last commit, and spaces in its name become dashes.

**Merge Branch** brings what another branch has into yours. **Rebase Onto** puts
the commits of your branch on top of another one. Both have the same list.

**Fetch**, **Pull** and **Push** (Ctrl+Shift+K) use native Git with the repository's
configured remotes, credential helpers and SSH. The status bar shows beside the
branch how many commits wait to be pushed (↑) and, as of the last fetch, to be
pulled (↓). Git > Changes has a button for each.

- Push gives a new branch a remote one with the same name. If someone else has
  pushed before you, it offers to pull first.
- After a rebase or an amend, the remote branch still has your commits as they were.
  Push asks before it replaces them, and names those that you do not have. It
  replaces nothing if someone else has pushed since the last fetch.
- Pull moves your branch forward. If both sides have new commits, it offers to
  rebase yours. `pull.rebase` in the settings of Git answers that for good.

Git in the Output pane shows progress, exit status and errors, also those of a
commit, and comes to the front when something fails.
Use **Cancel Git Task** to stop a running command. Git has no terminal in the
workbench, so authentication needs an agent, helper or askpass program.

Git works with the files on disk, so whatever changes them saves your edits first.
Git refuses to overwrite a file whose changes are not committed, and open files
follow what changes on disk. **Stash** puts staged and unstaged changes of tracked
files aside. **Pop** applies the latest stash.
[Git synchronization limits](docs/architecture.md#branches-and-remotes)

## Resolve conflicts

When a merge, a rebase or a stash stops because Git cannot merge some files, the
review opens at the first of them. They stand first in Changes, too, in a group
of their own. On the left is what both sides started from, and on the right is the
file with what each side made of it. `F7` and `Shift+F7` go through the conflicts
of all files, and the line above them tells how much is left to decide. Git >
**Conflicts** has these commands and those below.

Take one side or both with the buttons beside a conflict, or with
`Ctrl+Alt+1` for the side that is checked out, `Ctrl+Alt+2` for the other one and
`Ctrl+Alt+3` for both. **Combine** keeps what both sides changed in the same
lines, and appears where that is possible. Or type what the lines should be.
Every choice is an edit that `Ctrl+Z` takes back, and the keys work in an ordinary
tab, too. A file that one side deleted shows what the other one changed in it, with
**Keep the File** and **Delete the File**. One that is no text offers either side.

Check a file once no conflict is left in it. That marks it as resolved, and
unchecking takes it back. If you delete a resolved file by mistake, **Discard
Changes** brings it back as you staged it. When all files are, **Continue** commits the merge with
the message of Git, or with yours from the field in Changes, or goes on with the
rebase, whose commits keep their messages. **Abort** brings back what was there
before the merge, and Git > **Skip This Commit** leaves a commit out of a rebase.
Both ask first.

## Projects on other computers and in containers

**File > Open on Another Computer…** opens a window whose projects are somewhere else: on
a computer that you reach with `ssh`, or in a container of Podman or Docker. The list has
the computers of your `~/.ssh/config`, your containers, and those that the open projects
describe. A container that has stopped is started. You can also type a name, such as
`me@example.org` or `podman:tools`. In a terminal, `retrowork --on me@example.org work/app`
does the same.

The window, what you type and your settings stay on your computer, so typing is as fast as
ever. The files, Git, Cargo, rust-analyzer, the debugger, searches and terminals are
those of the other one. Each computer has a window and a session of its own.

You install nothing there. RetroWork copies a helper into `~/.cache/retrowork` when it is
not there yet, and talks to it through `ssh`, `podman` or `docker`. The other computer needs:

- Linux on x86-64 or 64-bit ARM, and a home folder that you can write to. If its type of
  processor differs from yours, install RetroWork with `--all-helpers`;
- the tools of your projects, such as Git, the Rust toolchain with `rust-analyzer`, and GDB
  15 or later.

RetroWork uses your own `ssh`, with its settings and keys. Each window has a connection of
its own, also when your terminals share one. What `ssh` or Git there want to know, such as
a passphrase or whether to trust a new computer, they ask in a dialog.

The status bar names the computer. When the connection is gone, because your laptop slept
or the network changed, go on typing. What runs there runs on, and what you save arrives
once RetroWork is connected again, which it does by itself. If `ssh` needs an answer for
that, the status bar says so, and a click on the name offers **Answer…**. The same menu has
**Connect Now**. If the helper itself has ended, for example because the other computer
was started again, RetroWork offers to begin again with the same files and your unsaved
text. If you want to do that later, choose **Connect Now** then.

A click on `http://localhost:8080` in a terminal or in the output opens the page of the
program there in the browser here. For any other program, click the computer's name and
choose **Forward a Port…**.

Some things are different there:

- *Open Containing Folder* and *Open Generated Documentation* are not available, as other
  programs here do not see these files. *Open in External Terminal* opens a terminal here
  that is connected with the other computer.
- *Delete* deletes for good after a question that says so, if there is no trash.
- A program with a window of its own cannot show it here.
- Most containers do not allow the isolated copy in which RetroWork tries a test that a
  model has written.

### Containers that projects describe

A project can say in `.devcontainer/devcontainer.json` which container its tools need. Open
the project, then **File > Open on Another Computer… > Container of …**. That also works
when the project could not be opened because its tools are missing here. A window opens for
it, and Output shows how the container is made, which can take some minutes the first time.
`retrowork --on devcontainer:. .` does the same in the folder of the project.

The [program `devcontainer`](https://github.com/devcontainers/cli#install-script) reads that
file and makes the container, so install that and Docker or Podman. For projects with a
Compose file, Podman also needs `podman-compose`. Like a build script, the file can also run
commands on your computer.

- Ports in `forwardPorts` are forwarded. Output says which number each one has here.
- Git there gets your name and e-mail address if it has none, and programs there can use
  the keys of your SSH agent while the window is open. For a linked worktree, the container
  also gets the `.git` folder of its repository.
- The container stops when you close the window, and so do the others of its Compose
  file. They go on if the file has `"shutdownAction": "none"`.
- The usual images for Rust have no GDB. To debug there, install it in the Dockerfile, or
  with `"postCreateCommand": "sudo apt-get update && sudo apt-get install -y gdb"`.
- When the file has changed, click the container's name in the status bar and choose **Build
  the Container Again…**.

## Start with files or folders

```sh
retrowork .                  # opens the folder as a project
retrowork src/main.rs:42:5   # opens the file at line 42, column 5
```

They open in the window that you have already, and otherwise beside what the
last session left open. Drop files or folders on the desktop launcher for the
same. There is one window for each state folder; `--state-dir DIR` starts
another one with a session of its own. `retrowork --help` lists all options.

## When something goes wrong

RetroWork keeps a log of itself,
`~/.local/state/retrowork-demo/retrowork.log`. **Help > Show Log** shows its
newest lines. It has what the Output pane shows, what the toolkit reports
about the screen and the graphics card, and everything that took the window
150 ms or longer. At 2 MiB it starts anew, and the one before stays as
`retrowork.old.log`. Start with `RETROWORK_LOG=debug` for more lines.

If a part of RetroWork fails, the next start says so in Output and names the
report about it, `last-failure.txt` in the same folder. The log and the reports
stay on your computer. They can contain names of your files, so look at them
before you give them to somebody.

## Install on Linux

### Fedora and Ubuntu packages

Download the x86-64 package for your system from the
[latest release](https://github.com/IllyaYalovyy/RetroWork/releases/latest).
In the download directory, run the command for your distribution.

- Fedora 45 — `sudo dnf install ./retrowork-*.x86_64.rpm`
- Ubuntu 24.04 LTS — `sudo apt install ./retrowork_*_amd64.deb`

Open RetroWork from the application menu or run `retrowork`. Install a Rust
toolchain with Cargo and rust-analyzer to work on Rust projects. See
[Requirements](#requirements) for debugging and coverage tools. To remove
the package, run `sudo dnf remove retrowork` or `sudo apt remove retrowork`.

### Build and install from source

From the source checkout, with the build requirements above, make
`cargo-about` available to Cargo (tested with 0.9.3). The installer uses GNU
coreutils, `sed` and `flock` from util-linux.

```sh
bash scripts/install.sh install
retrowork --version
"$HOME/.local/bin/retrowork-uninstall"
```

The default prefix is `$HOME/.local`. If that prefix's `bin` directory is
absent from PATH, the installer adds a `retrowork` symlink in a writable,
user-owned directory already on PATH. It reports an error if there is no
suitable directory or if another `retrowork` command is already on PATH.
Pass `--prefix /absolute/path` to choose another prefix and run
`PREFIX/bin/retrowork` directly or add its `bin` directory to PATH.

The script builds for the host in Cargo's release profile and installs the
`retrowork` binary, desktop launcher, icon, sample packages and third-party
crate license inventories. Find `third-party-licenses.html` and
`sample-plugin-licenses.html` in `PREFIX/share/retrowork`. Linux desktops
discover the launcher when `PREFIX/share` is on the XDG data search path.
RetroWork uses the system graphics stack and external development tools.
The script provides a source-based local installation without an updater
or distribution package.

It also builds the helper that RetroWork copies to other computers and into
containers, and installs it in `PREFIX/share/retrowork/helpers`, with the license of the
C library musl that it contains. That helper runs where the processor is of the same type
as here. Add `--all-helpers` to have one for x86-64 and one for 64-bit ARM. They need the
Rust targets `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, which rustup
installs together with the toolchain. Rust from Fedora's packages has neither. When a
target is missing, the script says so and leaves that helper out. For a program that you
start from the checkout, `bash scripts/build-helpers.sh target/debug/helpers` builds it.

**Help > About RetroWork** shows the same version, build profile, target and
compiler as `--version`. Run `retrowork --samples` to load the bundled samples
and their data. Supply `--packages DIR` or `RETROWORK_PACKAGES` to choose a
different package root. See the [plugin examples](docs/plugins.md#build-and-test-the-examples).

The installed uninstaller runs without the checkout and removes the PATH
symlink when it still points to the installed executable. You can also run
`bash scripts/install.sh uninstall --prefix PREFIX` from the checkout.
Installation refuses existing files at its destinations unless it can prove
they belong to RetroWork. Keep the ownership records in the prefix. The
installed files and records must share a filesystem that supports hard links.
Uninstall preserves settings, state and recovery data. Run
`retrowork-uninstall --purge` to also delete this user's `retrowork-demo` directories
under `XDG_CONFIG_HOME` and `XDG_STATE_HOME` (defaults `~/.config` and
`~/.local/state`). Close RetroWork before updating or removing it. If the
operation is interrupted, run the same command again.

## Run the demo

```sh
cargo run
```

This starts the project workbench without sample packages or a separate plugin
build. `cargo run -- --help` lists the options. Startup never searches the
working directory for packages.

To run the optional log, native-view and editor gutter samples:

```sh
cargo build -p retrowork-plugin-sample
cargo run -- --samples --packages "$PWD/packages"
```

With `--samples`, click the strip beside an editable source's line numbers to
toggle a bookmark. Hover a mark to read its description. These marks follow
source edits, undo and reload while the tab is open. Closing the tab or
restarting clears them.

The process sample is found beside the application executable, including
when Cargo uses a custom target directory. Installed packages can be selected
with `--packages /absolute/path` or `RETROWORK_PACKAGES`.

Use **File > New Project** to name a Rust package and choose **Binary** or
**Library**. Select its parent folder in the system picker to create
and open the project. **Project > New Package** uses the same form to create
a direct child of the active Cargo workspace and reload its tree. Cargo
generates the files and decides whether to include the new package in the
workspace. Existing destinations are refused. You can cancel before
submitting. If Cargo leaves files after an error, they stay at the path
shown in the error.

Use **File > Open Folder** (`Ctrl+O`) to open any folder; RetroWork works out
what it holds. A folder with a `.retrowork/project.toml` opens with those
settings. A Cargo checkout without one opens as it is, and gets the file when
you first save a shared build or run configuration. A Ninja project or a
folder without a build tool gets the file when it opens. RetroWork never
changes build manifests and never replaces a `.retrowork/project.toml` it
cannot read: Output names the folder and the problem, and you can fix it and
choose **Retry Discovery** in Project Health.

Each opened project joins the current window. Opening a folder that is already
open selects its project. If its `.retrowork/project.toml` cannot be used, the
last valid settings stay in effect; fix the file and open the folder again.

**File > Close Project** takes the selected project out of the window without
deleting anything. The tabs of its files and its review close with it, and all
others stay. If some of its files have unsaved changes, one question lists them:
Enter saves them, **Don't Save** gives them up, and Escape keeps the project open.
When you open the project again, its tabs come back in their groups and order, with
the same one in front, the pinned ones and the carets. A file that is gone is named in
Output. To open projects without their files, set `reopen-files = false` inside
`[projects]` in your settings. The tabs are remembered on this computer, not in
the project.

Sources, Tests, Resources,
Libraries, Documentation and Project Files organize logical roots; custom mappings
are supported in the [project configuration](docs/project-workspace.md).
Double-click a file to edit text with line numbers, selection, copying
and keyboard navigation.

**View > Terminal** (**Ctrl+`**) shows your shell in the bottom dock and gives it
the keyboard; there the same keys go back to the editor. It starts in the folder
of the active project. **Open in Terminal** (**Alt+Shift+T**, also in the menu of
Projects and Files) starts one in the selected folder, or from the menu of a file
in the folder with that file, and **Ctrl+Shift+`** another one beside it. Several
terminals have tabs. Cargo shells start with the workspace's resolved Rust
toolchain; build and run configuration variables are excluded.

Programs in the terminal get what you type, also a letter with Ctrl or Alt. The IDE
keeps combinations of two of Ctrl, Alt and Shift, and the function keys unless
a program fills the screen. Drag to select, copy with Ctrl+Shift+C and paste with
Ctrl+Shift+V; a middle click pastes what was selected last. The mouse wheel or
Shift+Page Up goes back through the last 10,000 lines. A click on a place in a
file, such as `src/main.rs:12:5`, opens it in the editor, and one on a web address
opens the browser. Closing a terminal asks first while a program runs in it.
The setting `terminal.shell` names another program than your login shell.

**Run > Run in Terminal** starts your program there, so that you can type into
it. It first builds what Run would start, with compiler messages in *Problems*
as usual, and runs nothing when that fails. **Run** (`F6`) does the same for a
run configuration with *Run in the terminal* (see below). What the program
wrote stays after its end, and its next run takes the same tab. Ctrl+C ends
it.

**Project > Open in External Terminal** opens the shell in a terminal of the
desktop instead, which stays open when the project or IDE closes.

On Linux, RetroWork looks for `xdg-terminal-exec`, `cosmic-term` and `xterm`,
in that order. You can override discovery in your user settings. For example,
to run COSMIC Terminal directly:

```toml
[terminal]
executable = "cosmic-term"
arguments = ["--no-daemon", "--working-directory", "{directory}", "--"]
```

The executable can be an absolute path or a name on PATH. Each list element
is one literal argument. An element equal to `{directory}` becomes the
selected path. The launcher must accept an executable and its arguments
after this list. RetroWork supplies the absolute `SHELL` from the IDE's
environment, with `/bin/sh` as the fallback. Shell startup files can still
change the directory or toolchain. Some desktop launchers report only that
they handed off a request, so later server or shell errors appear in the
terminal or its own logs.

The next start brings back the last session: the open projects, the open
source files in their tab order, the active tab, the cursor of each file, the
active project and the item selected in each project's tree. Projects reopen
in the background after the window appears. A project or file that no longer
exists or cannot be read is skipped and named in Output; restoring only opens
projects, so it never creates or changes one. File > Recent Projects
lists the last ten projects opened; choosing one opens it again, and one that
no longer exists is removed from the list. `--no-restore` starts with an empty
window and keeps the recent projects. The session is saved in the state
directory (`--state-dir`, by default `$XDG_STATE_HOME/retrowork-demo`), never
in a project, and is local to this machine. A start interrupted by a crash
brings back the last saved session, and unsaved text is offered separately
for restoring into the same tabs.

While no document is open, its place lists what to begin with: finding a file, a
text or a symbol, reviewing changes, opening a folder or one of the last projects,
the command palette and the settings, each with its shortcut.

Select a package or target under *Workspace Packages* for Cargo or *Build Targets* for Ninja,
then Build (`F11`), Run (`F6`), Test (`Alt+F6`) or Stop (`Ctrl+F2`) from the
Run menu or toolbar. On the toolbar, Build, Run and Test sit beside the *Build
Configuration*, *Run Configuration* and *Test Configuration* selectors they use, and
their tooltips say what they would start, such as `Run bin app (app, workspace) with Debug (F6)`.
View > Toolbar shows the buttons as icons with tooltips, the default, as icons
with their titles below, or as titles alone; the choice is kept with the
session. Tabs of files with the same name, in either editor group, also show what
tells them apart: the project, such as `lib.rs  astro`, when they are of different
projects or libraries, else the folders, such as `alpha/src`.

The *Output* pane shows what tools print, one source at a time: *Messages* of
RetroWork itself, *Build*, *Git*, *Language Server* and
*Assistant*, which has [what it was asked](#see-what-the-assistant-does). Choose the
source with the button above the text, in View > Output Source or in the command palette.
The choice stays over a restart. When a build or a Git command that you started
fails, its source is chosen and comes to the front, or Problems or Test Results
in front of it where these tell more. What you type never goes on in another
place: a pane that takes text, such as the Terminal or a search field, stays in
front, and the status bar tells of the failure. From a list or from output that
is only read, the keyboard goes to the pane that comes in front of it. *Build*
streams the tool's output with its state. A click on a place in a file or on a
web address in it goes there; *Problems* lists errors first, then warnings and
notes, and comes to the front when a build fails. Selecting a problem shows its
line in a preview tab and everything the compiler said about it beside the list:
its text line for line and in colour, links to the other places it names, and
the explanation of its error code. The text can be selected and copied.
Double-click a problem or press `Enter` to go on in the editor.

Where the compiler suggests a change, **Apply** below its text makes it in the
editor, and one Undo takes it back. In the editor the same changes are the first
in the list of Code Actions (`Alt+Enter`) on the line of the problem. They stay
at hand while you edit around them; once the text that they are for changes,
they are no longer offered.

You do not need the list to go through problems:

| Action | Shortcut |
|---|---|
| Go to the next or previous problem | Ctrl+., Ctrl+Shift+. |
| Read the problem at the caret in full | Ctrl+F1 |

The status bar names the problem on the line of the caret; click it to read all
of it. The list follows the caret, and the choice stays on the same problem when
a build or the language server refreshes the list. Nothing opens over the text
while you work.

What a build, a run, a test or a check found is underlined in the editor too,
and moves with its text as you type, so the next problem is still found after
the lines above it changed. Once you edit the text of a problem its underline
goes, and the list shows it muted until the next build or check, or until an
undo brings its text back. A problem of more than three lines, such as one about
a whole file, is underlined only in its first line.

### Check, lint, clean and document Cargo projects

Select a workspace, package or target in Projects. The Run menu and the
selection's context menu offer **Check** (Ctrl+Shift+F8), **Clippy**
(Ctrl+Shift+F9), **Clean** (Ctrl+Shift+F11) and **Build Documentation**
(Ctrl+Shift+F12). Build in Output shows each Cargo command. Hover over a
command line to read it in full. Check, Clippy and
Build Documentation use the active build configuration and offer to save
edited sources as Build does. At a workspace root these commands use
Cargo's default members. Open a Check or Clippy problem to jump to its
source. Clippy problems include their lint names. If Clippy is missing,
RetroWork shows the installation command for a rustup-managed toolchain.

Cargo can clean an entire artifact directory or one package across profiles.
Selecting a target for Clean cleans its owning package. Clean keeps the
configured artifact location and environment, honors Cargo's dry-run flag,
and skips compilation options
such as features and the build profile. Cargo's package clean can leave
generated documentation in place. Build Documentation generates HTML for
the selected packages, libraries, binaries or examples, without dependency
docs. Select the package to document code used by a test or benchmark.
After a successful documentation build, **Run > Open Generated
Documentation** opens the first matching index reported by Cargo using the
system browser. The offer lasts until another task starts in that project.
Only one project task runs at a time and **Stop** cancels it.

### Debug Rust

Open a Cargo project and choose a binary or example, or choose a named run
configuration. **Debug > Start Debugging** (`Ctrl+F5`) uses the same workspace
save confirmation as Build, Run and Test. Cargo builds the target with debug
information and the adapter launches the resulting executable with the
selected arguments, environment and working directory.

Select a case in **Test Results** and choose **Debug > Debug Test** or the
case's **Debug Test** context action. With the caret inside a test function,
choose **Debug > Debug Test at Cursor** (`Ctrl+Shift+F5`). The cursor action
needs rust-analyzer to identify the test and target. Cargo builds that target
with debug information and supplies the harness path. The debugger runs only
the selected case, including an ignored case. This uses Rust's standard unit
and integration test harness with an executable that can run locally.
Documentation tests, custom harnesses and whole test modules are outside this
workflow.

Click a line number or left of it, or press **F9**, to toggle a breakpoint.
It is a red disc, and hollow when the debugger cannot use it. An arrow and a
band mark the execution line when the program stops. Breakpoints move with edits and
are stored per project in the machine's state directory.

Right-click the disc and choose **Edit…**, or press **Shift+F9** in the line, to
say what the breakpoint does. A **Condition** such as `word == "fox"` is checked
each time the program comes to the line. **Skip First** leaves out the first
times. A **Message** such as `{word} of {words.len()}` goes to the Debug Console
with the values of the expressions in braces, and the program does not stop. The
disc has two lines in it when it counts only sometimes, and is blue when it
writes a message. **Debug > Breakpoints** lists the breakpoints of the open
projects. A check box turns one off and on without losing what it does, and
**Delete** removes it. When a condition cannot be checked, for example because it
has a name that is unknown in this line, the program stops and the pane says why.

The Debug menu and the toolbar of the *Debug* profile offer **Continue** (F8),
**Pause** (Shift+F8), **Step Over** (F10), **Step Into** (Alt+F11), **Step
Out** (Shift+F11) and **Stop Debugging** (Shift+F2). **Restart Debugging**
(Alt+F5) ends the program, builds it with your last changes and starts it
again with the same configuration. It also starts again what was debugged last
when no program runs. **Run to Cursor** (F4) lets the program go on until it
reaches the line of the caret. A program that panics stops too, at the line of
your own code that led there; **Debug > Stop at Panics** turns this off.
During the save or build phase, use **Run > Stop** (Ctrl+F2).

Steps go from line to line of your own code. **Step Into** enters your functions
and the ones of dependencies, not the standard library; where that calls your
closure, it enters the closure. After the end of a closure, **Step Over** goes to
its next call, and in the end to the line that led to it. After **Pause**, the
first step brings you back to your own code.

Linux defaults to GDB through the Rust toolchain's pretty-printer wrapper.
To use CodeLLDB, set `debug-adapter = "codelldb"` in
`[rust]` in the user settings. Set `debug-executable` there when the
adapter is outside PATH. CodeLLDB 1.12.1's stdio entry point is supported by
configuration. There is one debug session at a time. The program runs beside the files of
the project, without an interactive terminal.

On Linux with GDB selected, choose **Debug > Attach to Process**. Type part of
a process name or PID to filter the list for your account. Select a row
and press Enter in the filter to attach. The process pauses when GDB attaches.
**Debug > Detach** or **Shift+F2** disconnects and lets it continue.
If Linux denies tracing, the IDE reports the adapter's error and points
to account and ptrace restrictions. Launch the program under the debugger
or ask your administrator about authorizing the debugger. If debug
information is missing, rebuild with debug symbols and stripping disabled,
restart the process, and attach again.

While stopped, open **Debug > Threads and Call Stack** to select a thread or stack frame.
Selecting a frame opens its local source when available. **Variables**
shows the selected frame's arguments and locals, each in one line such as
`Some("fox")` or `Vec(size=2) = {1, 2}`. A reference shows what it points to.
Click a value to see its parts. What is open stays open when you step, and a
value that is not what it was at the last stop has another colour. **F2** or a
double click gives a number, a character or a boolean another value, **Ctrl+C**
copies a value, and its context menu adds it to the watches. An optimized build
does not keep all values.

In **Watches**, enter an expression and press Enter, or choose **Add to
Watches** in the context menu of the editor for the expression at the caret.
An index works for collections too, as in `tokens[2].kind` or `counts["fox"]`.
So do the comparison with a text or with a variant, `kind == Kind::Word`, and
`len()`, `is_empty()`, `is_some()`, `is_none()`, `is_ok()` and `is_err()`.
**F2** or Enter changes the expression of a watch and **Delete** removes it.
Watches evaluate in the selected frame at each stop and are kept for the next
session and the next start. They never call a function of the program.
**Debug Console** shows what the program writes, until the next session starts,
and evaluates expressions in that frame. An assignment such as `counts[0] = 5`
changes the value in the program. When a program ends without a stop, the console
names the breakpoints for which it has no code.

**Edit > Find in Projects** (`Ctrl+Shift+F`) shows the **Search** pane with the
keyboard in its text field. A text that is selected in the editor is already in
it. The list below follows what you type: under each file are its lines with a
match, with their numbers and the match marked. The buttons beside the field
match the case, match whole words only, or take the text as a regular
expression, which is applied to each line.

Enter or the down arrow goes to the list. The arrow keys then show each place in
a preview tab while the keyboard stays in the list, Enter opens the place, and
Escape goes back to the editor. **Go > Next Result** and **Previous Result**
(`Ctrl+Alt+Down`, `Ctrl+Alt+Up`) step through the list from anywhere, and **Go >
Back** returns to where you were before you looked at it. The lines follow your
edits: a line that moved leads to its new place, and one that no longer has the
match says **changed** or **deleted**.

The second field limits the search to some files: names, folders or paths with
commas between them, such as `*.rs, src/bin, !tests`. An exclamation mark
leaves files out, and a slash at the start stands for the folder of the
project. **Find in Folder** in the context menu of a folder fills this field.
The list beside it chooses the current project, the open files or all open
projects. Text that is not saved is searched as it is on the screen. The same
files are left out as in Find File; the last button includes generated files,
`vendor`, `node_modules` and the folders of libraries. The list ends at 1,000
lines. Files over 4 MiB are not searched, and the line behind the fields says
so.

**Edit > Replace in Projects** (`Ctrl+Shift+H`) adds a field for the new text.
Each line in the list then shows the old text struck through with the new one
behind it. Clear the check box of a line or a file to leave it out, and press
**Replace**. An empty text deletes the matches. With a regular expression, `$1`
and `${name}` stand for its groups and `$$` for a dollar sign.

Open files change in the editor and stay unsaved, the others are written to the
disk. A file that cannot be written or that changed since the search is left out,
and Output says why. **Undo** beside the fields, or **Edit > Undo Project
Replacement**, takes the last replacement back as a whole. If one of its files
changed since, nothing is taken back and the status bar says which one.

After a jump, Go > Back (`Alt+Left`) returns to where you were and
Go > Forward (`Alt+Right`) goes there again. A jump is a definition,
reference, symbol, problem, test result, Find File or Projects selection that
opens another file, or one of these or Go to Line moving more than ten lines
within a file. Looking through the lines of a search is one jump, however many
places you look at. A closed file is opened again; a file that no longer exists is
skipped with a message; a place past the end of a shortened line or file lands
at that end. Each direction remembers 50 places until you quit. Places are
line and column numbers, so they do not move with later edits, and moving the
cursor by hand or switching tabs adds nothing.

`Ctrl+Shift+P` (View > Command Palette…) lists every command with its place and
shortcut. Type a few letters to narrow the list: they match at the start of
words (`gtl` finds Go to Line) or as three or more in a row inside one, words
match in any order, and capitals make the match case sensitive. Other words
find a command too, such as `diff` for Review Changes or `sidebar` for Left
Dock. `Up` and `Down` move the highlight, and `Enter` or a click runs the entry
where you were, with the same document, selection and cursor. A command that
cannot run now is shown muted with the reason, below the others, and stays open
if you try it. A command
with choices, such as a build configuration or a recent project, has one entry
for each choice, and so does each other set of arguments a control or shortcut
runs a command with. `Escape` or a click outside closes the palette and gives the
keyboard back. A command without an availability rule is listed as ready and says
why it did nothing, as from its menu.

Before you type, the palette lists the commands you pinned, then the ones you
ran from it last. Four keys, also buttons on the highlighted row, act on the
command: `Alt+P` pins it or unpins it, `Alt+H` hides it from the palette,
`Alt+T` puts a button for it on the toolbar, and `Alt+Enter` asks for another
shortcut. Hidden commands are listed by **N hidden** at the bottom, where
`Alt+H` shows them again. These choices survive a restart. Settings change the
rest: `palette.width` and `palette.height` in pixels, `palette.position`
(`"top"` or `"middle"`), `palette.recent-commands` (how many recent ones, `0`
for none) and `palette.unavailable-commands` (`false` leaves out what cannot
run now).

`Alt` with a letter opens a menu; hold `Alt` to see the letters underlined in the
titles. `Up` and `Down` go through its items, `Left` and `Right` to the menus
beside it or into a submenu, and `Enter` runs the item. Commands that have no
meaning now, such as the steps of the debugger without a session, are left out.
The others stay in their place, and a tooltip tells why one cannot run.

Right-click for the actions that apply where you click. A node in Projects
offers Open (for files and targets with a source), Build, Run, Test and Close
Project; a test in *Test Results* offers Rerun Tests and Rerun Failed Tests; a
row of *Language Servers* offers Restart Language Server, which restarts only
that server; the editor offers Cut, Copy and Paste, and what else can be done
with the text there, such as going to a definition, renaming or showing the
history. The right-click first selects the node or row under the pointer, and
in the editor moves the cursor to the clicked place. A right-click inside a
selection keeps the selection for Cut and Copy, while the Go and Code commands
still act on the word you clicked. What has nothing to do with the place, such
as Go to Definition in a plain text, is only in the menu bar, with the reason
why it cannot run. Other items that cannot run just now are shown disabled,
with the reason beside them. The `Menu` key or `Shift+F10` opens the menu of
the editor while it has the keyboard, and otherwise of the node or row
selected in the tree or list you clicked last. `Escape` or a click outside
closes a menu without running anything. Run and Test there start the
row under the menu, also when a configuration is chosen. Log tables have no context menu.

**File > Settings…** (`Ctrl+,`) shows every setting with a control that changes
it. Type words into the field at the top left to find a setting by its name or
its explanation, or choose a section below it. A choice applies at once; a text
applies when you press Enter or leave its field, and Escape takes back what you
typed. The button behind a value that you changed gives the setting its default
again.

The values are kept in a settings file, which you can also edit by hand:
*Open Settings File* opens it in the editor, and creates it with every setting
described in comments. Settings are TOML: `result-limit = 50` inside
`[file-finder]` sets `file-finder.result-limit`. A project can have a settings
file, too, `.retrowork/settings.toml`, for everyone who works on it. Its values
come before yours, and the page only shows them. With several projects open, the
active one's file applies. Your own file is
`$XDG_CONFIG_HOME/retrowork-demo/settings.toml`, or the one given with
`--settings`. Saved changes apply at once. A file with an unknown
key or an invalid value is not applied; the Output and the Settings page
name the file, key and reason, and the last valid values stay. Settings that
are read only at start-up say so and can be set only in your own file, because
they are read before any project opens. Settings files are shared configuration:
keep secrets and machine-local values out of them.

Choose **View > Theme** to change the colours of the workbench, the editor and
syntax highlighting together. On Fedora COSMIC, try **COSMIC Auto**. It follows
the desktop's light or dark mode. On Linux it also picks up the desktop accent
for links, buttons, focus rings, selections and the caret. RetroWork adjusts
the accent for contrast and uses COSMIC teal if the desktop supplies no colour.

For a fixed palette, choose **Light** or **Dark** within one of these families.

| Family | Colours |
| --- | --- |
| COSMIC | Neutral grey panels and a teal accent |
| COSMIC Ember | Warm ivory or plum panels with bronze or gold accents |
| GNOME Adwaita | Soft neutrals, blue controls and violet keywords |
| KDE Breeze | Cool grey panels, sky blue highlights and bold keywords |
| High Contrast | Black and white surfaces with strong borders |

The same choices work in Settings and in the settings file. Set
`workbench.theme` to the displayed name, for example `"COSMIC Auto"` or
`"KDE Breeze Dark"`. The original values are `"light"` (the default), `"dark"`
and `"system"` (**Same as the Desktop**), which follows light or dark mode
using the original colours. Changes take effect when you save the file.

More themes come from files in the folder `themes` beside your settings file, which
is `~/.config/retrowork-demo/themes/` by default. They have the format of the
component library. [Its own theme files](https://github.com/longbridge/gpui-kit/tree/main/themes),
for example Catppuccin, Gruvbox and Solarized, work as they are, and a copy of one is
a good start for a theme of yours. A saved change shows at once, and Output tells
which colours of the chosen theme have no effect. Sizes of fonts in a theme are not
used, because your settings decide about them. A custom theme that shares a
name with a COSMIC, GNOME or KDE theme takes precedence.

`workbench.scale` is the size of everything in the window, in percent from 50 to 300.
**View > Window Zoom** changes it in steps of ten. The shortcuts are those for the
size of the source text with Shift: Ctrl+Alt+Shift with `=`, `-` or `0`.

`editor.font-family` (empty uses the theme's monospace font),
`editor.font-size` (6 to 72 pixels), `editor.tab-width` (1 to 16 columns),
`editor.insert-spaces` (`false` indents with tab characters),
`editor.soft-wrap`, `editor.show-whitespace`, `editor.indent-guides` and
`editor.breadcrumbs` apply to every open editor at once. **View > Source Text**
changes the size, soft wrapping, the marks and the line above the text without opening
the file:

| Command | Shortcut |
| --- | --- |
| Zoom In / Zoom Out / Reset Zoom | Ctrl+Alt+= / Ctrl+Alt+- / Ctrl+Alt+0 |
| Soft Wrap: a long line goes on in the next row | Alt+Z |
| Whitespace: marks for spaces and tabs | |
| Indent Guides: a line for each level | |
| Breadcrumbs: a line above the text with its folders and the code around the caret | |

The lines of a review never wrap, so that both sides stay level. The two
indentation settings decide what Tab and automatic indent after `{` insert.
For a file, a `rustfmt.toml` (Rust files only: `tab_spaces`, `hard_tabs`) and
then an `.editorconfig` (`indent_style`, `indent_size`, `tab_width`) take
precedence over these two indentation settings, part by part. The status line
under the editor names the indentation in effect and where it came from, for
example `Spaces: 4 (rustfmt.toml)`. Those two files are read when a file opens
or is saved under a new name and when one of them is saved in RetroWork; a
change made by another program applies after the document is reloaded or
reopened. A font family that is not installed is replaced by another font.

A save can also remove the spaces and tabs at the ends of lines and end the file
with a line break. RetroWork does so when an `.editorconfig` asks for it
(`trim_trailing_whitespace`, `insert_final_newline`). Without one,
`editor.trim-line-ends` (`"none"`, `"edited"` for the lines that you changed, or
`"all"`) and `editor.final-line-break` decide. The change is one step for Undo.
Building, running and staging save a file exactly as it is.

A file keeps its line breaks. When the first line ends with CRLF, as on Windows, so do
the lines that you add or paste, and the status bar shows `CRLF`. A click there, or
**Edit > Line Breaks**, changes all lines of the file to LF or CRLF in one step for
Undo. `end_of_line` in an `.editorconfig` sets the line breaks of the whole file when it
is saved.

A file over 4 MiB, or one that is not UTF-8, opens read-only, and the line below the
text says why. One over 4 MiB has no colours, does not wrap and is not analysed. Such a
file is not followed on disk: **File > Reload from Disk** shows later changes. In place
of a file over 64 MiB, or of one that is no text, such as a picture, a button opens it in
the application that the desktop uses for it.

With `editor.auto-save = "leaving"` a changed file is saved when you go to another
file or window.

Each save keeps the text that the file had before. So does a change by another
program to an open file, a change that you discard, and a replacement in files that
are not open. File > Local History (`Ctrl+Alt+L`), also in the context menus of the
editor, its tabs and the project trees, shows the file beside one of these texts. You
can go on writing there and take back single changes. `Alt+PageDown` and `Alt+PageUp`
go to the version before and to the one after, and Restore gives the file all of the
text again, as an edit that Undo takes back. The texts stay on your computer, outside
of the project, 100 for each file at most. `local-history.days` (30) says for how
long, and 0 keeps none.

New project actions use the active *build configuration*. Cargo projects start
with Debug and Release; the *Build Configuration* selector on the toolbar and
the Run menu switch between them. A build configuration holds the Cargo
profile (dev, release or a custom profile from the workspace manifest),
features, all features, no default features, a target triple, extra Cargo
arguments and environment variables. A *run configuration* names a binary,
example or test to launch, its arguments, working directory and environment,
and may pin a build configuration; with *Run in the terminal* its program can
read what you type. Run (`F6`) launches the one chosen in the *Run
Configuration* selector, or the target you last clicked in Projects when its
*Selection* choice is chosen. That choice names the target, its package when
the project has several, and its project, such as `Selection: bin app (app,
workspace)`, or the project alone when the project itself is selected. A
choice that Run cannot start, such as a library or a project without a binary,
is marked with a warning and the reason in the selector, its menu and Run's
tooltip.

A *test configuration* names tests: those of the whole project, of some packages, of
one target or of one module of a target, or single tests by their names. It has its own
arguments, working directory and environment, and may pin a build configuration. The
*Test Configuration* selector after Test chooses the one that Test (`Alt+F6`) and Test
with Coverage use. Its first choice, *Selection*, stands for what is selected in
Projects. **Save as Configuration…** at the top of *Test Results* gives the run that is
shown there a name, such as three tests that failed in Release, so that you can choose
it again on another day. A configuration holds one run: tests of several targets are
chosen by their names. If a named test has no result, because it was renamed or removed,
Test Results says so.

Run > Edit Configurations… (`Alt+Shift+F10`), also at the end of the three lists on
the toolbar, opens a dialog with the configurations on the left and the values
of the selected one on the right. A value applies as soon as you choose it; a
text applies when you press Enter or leave its field, and Escape takes back
what you typed. A value that cannot be used stays in its field with the reason
below it. The values go to `.retrowork/project.toml`, which can also be edited
by hand. Those under *Only on This Computer*, such as machine paths and
passwords in the environment, stay in the application's state folder, like the
active choices. Build in Output shows the configuration and the command, as you
would type it in a terminal. Names of profiles, features and target triples
are checked against the workspace manifest, `cargo metadata` and `rustc
--print target-list`; a hand-edited file with errors is reported and the last
valid configurations stay in effect. If the file changes while the dialog is
open, your next change is refused and the dialog shows the new content.

A run configuration whose target does not exist now, such as on another branch,
is kept. The dialog marks it *target missing*, and you can change or delete it
there. The toolbar offers it again when the target is back. The same is true for a
test configuration, which is marked *cannot run now*. Ninja projects have no build
configurations.

*Test Results* lists the run, its test programs and their tests, each with an
icon for its state. Failures come first, with their reason in the row, and
what the first one printed is beside the list. Select another test to see its
output, or the run to see everything the tools printed. `Enter` or a double
click opens the place of the failure, or the test itself. Programs whose tests
all passed stay closed, and those without tests are left out. All programs
run, also after one of them failed. Type to find a test by its name. Rerun
Tests (`Shift+F6`) repeats the selected test, program or the whole run, and
Rerun Failed Tests (`Ctrl+Shift+F6`) the failures, in the same package and
with the same arguments and run or test configuration. Each row has a button for
Rerun Tests. At the top of the pane, **Rerun All** repeats the whole run and
**Rerun Failed** the failures, with their number.

The icon beside a test in the editor runs or debugs it. It also shows how the test
ended when it ran last: with a check mark, or with a red cross after a failure.

**Run > Run at Cursor** (`Ctrl+Shift+F10`) and **Test at Cursor** use
rust-analyzer to run the innermost test function, test module or `main`
containing the caret. Open the file's Cargo project first. The cursor commands
use that project's active build configuration and the target identified by
rust-analyzer. Tests appear in *Test Results*. The test harness captures test
prints and panic diagnostics to keep parallel result lines intact. Program
output stays in *Output*, under *Build*. Disabled menu items explain when analysis is
unavailable or the caret has no supported runnable. Module launches use the
module path reported by rust-analyzer. RetroWork lists tests in the resolved
Cargo package and target, then runs the module's fully qualified test names in
bounded batches of exact matches. A module listing is bounded to 20,000 test
names and 2 MiB of name text. Running a program leaves the previous test run
available to Rerun Tests and Rerun Failed Tests.

**Run > Rerun Last** (`Ctrl+F6`), also a button after Test on the toolbar,
repeats the last Build, Run or Test at once, including those from the cursor and
from Test Results. It uses the same tests, arguments and configuration, even if
another configuration or project is active by then. The tooltip of the button
says what it would start, and the status bar what it started. The last action is
kept over a restart. Its project must be open and its target must still exist.
**Debug > Restart Debugging** repeats what you debugged last, but not after a
restart.

**Project > Project Health** shows each open Cargo workspace's Rust toolchain,
compiler version and rustup's selection reason. Rustup can select a toolchain
through a workspace or ancestor toolchain file, a directory override, the
environment or its default. It also shows how rust-analyzer was started. A
workspace uses one toolchain, including when a Run configuration changes
directories. Build in Output leaves out what pins the toolchain, and the options
that make Cargo report to the IDE. Selection and missing components update
after filesystem changes or **Reload Project**. Existing tasks finish with the
toolchain they started with.

Project Health lists missing tools and the command to add a component to a
rustup-managed toolchain. RetroWork installs nothing. With a system Rust
installation, RetroWork selects tools from the workspace's inherited PATH
and keeps that selection when Run changes directory or sets PATH. The
configured PATH still controls the lookup order for tools such as C
compilers and linkers. Install missing system or custom-toolchain tools
through their distribution. If Rust sources are missing, rust-analyzer can
still analyze the project, with reduced standard library support.
Project Health shows toolchain details and missing tools beside the error
and Retry Discovery when the project cannot read its Cargo manifest.

**Project > Reload Project** rediscovers the selected project in the background.
Cargo projects also refresh after saved or external changes to workspace manifests,
`Cargo.lock`, `rust-toolchain` or `rust-toolchain.toml`, and `.cargo/config.toml`.
Added, renamed and deleted files appear under the project's logical folders.
If the RetroWork configuration becomes invalid, those folders keep updating
using the last valid mappings.
The editor tabs, tasks and choices for surviving targets stay in place. Removed
targets are reported in Output. Project Health shows a Cargo error while the
last valid project tree stays visible. Save a fix or use its Reload Project
action to retry. Workspace analysis reloads after successful metadata changes.
Refresh reads saved files and monitors the project rather than machine-wide
Cargo or toolchain settings. It polls for changes when directory watches reach
their limit or are unavailable.

The first Rust file opened from a Cargo workspace starts one rust-analyzer
for the workspace. Open files from its packages share unsaved edits with
that server. Standalone Cargo packages and nested workspaces have their own
servers. Closing a project closes its tabs and stops its workspace server. Open the
project again to get both back.
Cargo must be able to resolve the workspace from its manifests.

The status bar names the project and shows when analysis is loading, working,
ready or unavailable. Activities such as indexing and checking use the titles
and percentages the server sends. If a language action finds nothing while
analysis is loading, RetroWork says the results may be incomplete. When the
selected project's workspace lookup fails, the status bar shows that failure
alongside any active work reported by another project. Interactive
requests time out after eight seconds, or after thirty seconds if they overlap
server-reported work. Searches through the whole project, such as Find
References, have a minute, and so has the first request of each kind, because
rust-analyzer builds what the later ones reuse. You can retry the action on the
same server or restart it from Project Health.

Look for a warning mark in *Projects* and open the *Project Health* tab to see
discovery, language-server and last-build failures. Double-click the matching
Retry or Restart action. Retry Workspace Lookup reruns Cargo's workspace lookup
after you repair a manifest. Retry Discovery opens the same folder
again and uses its configuration if it has one. Build retry uses the failed build's
scope and the current build configuration. Use **Tools > Show Language Server Log** for
the active project's recent server stderr and protocol trace. The log is
bounded and starts fresh when the server restarts.

In Rust files of Cargo projects, rust-analyzer's errors and warnings are
underlined in the editor and listed in *Problems* with the build's.

Use **Code > Format Document** (`Alt+Shift+F`) to format the current buffer,
or **Code > Format Selection** for selected lines. Selection formatting with
rust-analyzer requires nightly rustfmt. rust-analyzer runs rustfmt using the
file's project configuration and the Cargo crate's edition. Each formatting
change is one undo step, and the editor follows the cursor through the edits.
**Code > Organize Imports** appears when the server advertises that source
action or returns an applicable edit when RetroWork checks for it.
Install a missing formatter with `rustup component add rustfmt`.

To format before **Save** and **Save All**, set `format-on-save = true` under
`[editor]` in Settings. The default is off. A failed or timed-out formatter
leaves the save snapshot unchanged and reports the reason. Later typing
stays unsaved. Save As writes the current text to the chosen destination.
Build, Run and Test save the exact revisions you approved.
Rustfmt formats only what it can parse, so a syntax error stops it. RetroWork
names the first one that the analysis found, or else reports that formatting
could not be confirmed. **Tools > Show Language Server Log** shows any
separate diagnostics from the formatter process.

The Go menu offers Go to Definition (`F12`), Go to Declaration, Go to Type
Definition, Go to Implementations, Show Call Hierarchy, Find References
(`Shift+F12`) and Document Symbols (`Ctrl+Shift+O`). A single definition,
declaration, type or implementation opens at once. Other results are listed in
the **References** pane, which gets the keyboard: each file with its lines, the
name marked in them. The keys are the same as in the Search pane, and the lines
follow your edits. The call hierarchy lists the lines that call the function and
the functions that it calls.

**View > Outline** (`Ctrl+Alt+U`) hides or shows Outline, below Projects.
It follows the active file and refreshes after unsaved edits while leaving
keyboard focus in the editor. Click a symbol to jump to its name. The
innermost symbol containing the caret is highlighted, and comes into view when
you move the caret. While you type, the rows stay until the new ones are known.
An icon tells what each symbol is, and its type or signature follows its name. The
button beside the tab sorts the symbols as in the text, by name or by kind. The
view shows up to 1,000 symbols and uses the hierarchy the language server supplies. A flat
server response appears as a flat list. Files without a server that supports
document symbols show an explanation.

Go to Symbol (`Ctrl+T`) opens a list over the window. Type a part of the name
of a function, type or other item; the best matches of the workspace come
first, each with what contains it and its place. `module::name` narrows the
list to a module. Enter or a click opens a symbol, Escape closes the list. No file
has to be open: the list starts the language server of the project. While that
still reads the project, the list says so and shows what is found so far.

Go and Code commands that require a server are disabled with a reason when the
server does not advertise their method.

rust-analyzer analyses with the features, target triple and environment
of the workspace project's active build configuration or Cargo defaults for
a workspace opened only through files. Switching to a configuration with
different analysis settings restarts the shared server, which
gets the open files again with their unsaved text.

The first time that a Cargo project opens on this computer, a line at the top of
*Files* and *Projects* asks whether RetroWork may run its code to analyse it: build
scripts, macros and checks. **Allow** switches all three on for this project and checks
it at once. **Allow for All in** *folder* does the same for every project in the folder
above it, now and later, except for those with an answer of their own. With **Not Now**
they stay off. The question does not come back after an answer. As long as something is
off, the status bar says what, such as `Macros and checks are off`. A click there offers
**Allow Project to Run Its Code**.

**Run > Rust Project Settings** shows and changes the same for the active Cargo
project: build scripts, procedural macros and checks. What you choose there is saved on
this machine for that project and counts more than the answer. Enabling an option that
runs code asks for confirmation. Procedural macros require build scripts. Turning build
scripts off also turns procedural macros off. Analysis of disabled generated code
can be incomplete. Changing the project policy restarts its rust-analyzer
with the open files and their unsaved edits.

A project whose checks are on is checked with **cargo check** or **cargo clippy** when
it opens, also after a restart. If several projects are open, one is checked after the
other, first the one of the file in front. Another check runs after a successful save of
a Rust source file or Cargo manifest in the workspace, including a
member outside the workspace root. Cargo can run
scripts and macros during either check, independently of the analysis settings.
The latest check result appears in *Problems*, where it replaces what the last
build found, and is underlined in open editors. A newer save cancels the running
check and replaces any pending request. Checks keep what they build in the folder
`retrowork-check` in the target directory of the project. Therefore only the first check of
a project compiles all its libraries, and Build and Run can go on beside a check.
`cargo clean` removes that folder too. Normal Exit gives session persistence up to ten
minutes. Choosing Exit again skips the wait.
Problems reports an incomplete result if Cargo exceeds the record size or
diagnostic count limit.

**Complete** (`Ctrl+Space`) opens a list at the caret using the current open
buffers. It opens only when you ask for it. An icon tells what each name is, its
type stands on the right, and the documentation of the selected name is shown
beside the list. Type or press Backspace to refine it. Use the arrow keys or
Page Up and Page Down to select a choice, then press Enter or Tab to accept it,
or click a choice once. Escape or a click outside closes the list. One editor undo
removes the insertion and any import it added.

A completed call has the names of its parameters in the place of its arguments,
each in a frame, and the first one selected. Type over it and press **Tab** for the
next one, or **Shift+Tab** to go back. The last Tab goes behind the call. Escape
ends this at once, and so does a caret somewhere else. An argument can be a call
that you complete in the same way. With `rust.fill-arguments = false` a call only
gets its parentheses.

Code Actions (`Alt+Enter`) lists the changes that the compiler suggested for the
problems on the line, and then those that the language server offers at the
caret, in the same way. A change of the open file is made at once. Tab goes through
what it leaves open, such as each `todo!()` in the arms that it adds to a `match`.
What is extracted, for example a function or a variable, gets its name from you: a
dialog asks for it, and Escape keeps the name that was made up.

**Show Documentation** (`Ctrl+Alt+D`) opens the *Documentation* pane on the
right. It explains the code at the caret: its declaration, its documentation
and, inside a call, the function that is called and the parameter that comes
next. Signature Help (`Ctrl+Shift+Space`) opens the same pane. While it is open
it follows the caret and leaves the keyboard in the editor. The pin beside its
tab keeps the text until you ask again. A link to a type or function opens its
source, and other links open in the browser.

**Show Types** (`Ctrl+Alt+T`) opens the *Types* pane beside it. It lists the lines
of the function at the caret whose code leaves something out, with that put into
them: the types of variables and closures, the type after each step of a chain of
calls, what a closure captures, and lifetimes. The source text itself stays as it
is. Click a line to go to it. While the pane is open, it follows the caret from
function to function.

**Suggestions** (`Ctrl+Alt+I`) opens a pane on the right that helps while you
write. Nothing appears in the text by itself, and the pane never opens on its own
or takes the keyboard. It lists what the code at the caret still lacks:

- Between the braces of a value, such as `Order { … }`, the missing fields, with
  their types, their documentation and a value for each: a variable that has the
  name and the type of the field, or else a usual value such as `String::new()`.
- In a `match`, the arms for the cases that it does not handle.
- In an `impl` of a trait, the items that the trait asks for.
- Where a struct is defined, the fields that code in open files uses already
  although the struct has none of the name.

All this comes from rust-analyzer. `Ctrl+Alt+I` adds the selected entry and
selects the next one in the list. A new value is selected in the text, so typing
replaces it. A double click on an entry or Enter does the same.

While you begin a function, the pane also lists functions of the project whose
names, types and documentation are much like those of the new one. Click one to go
there.

A model can do more, once you [choose an assistant](#choose-an-assistant) in the
pane:

- When you have written the signature of a new function, it tells whether the
  project or the standard library has such a function already, and how that one
  fits. **Write it anyway** puts the answer away.
- It proposes fields for a new struct from its name, its documentation and the
  code around it, and values that fit this code.

Each question sends the struct to the assistant, with the code around it up to
12 KB, or the signature of a new function with those of the 20 functions that are most
like it. With Claude, one is worth about a tenth of a cent at the public prices. What it
notices about the functions that you change is said in
[Comments](#comments-that-come-by-themselves).

**Write Tests** (`Ctrl+Alt+W`, or the context menu) has
[the assistant](#choose-an-assistant) write tests for the function at the caret.
The *New Tests* panel lists them after they ran: what
each one checks, and whether it passes. Beside the list is its code and, for a
test that fails, what it printed. Such a test expects something wrong, or it has
found a mistake in the function. Enter or a double click puts a test into the
test module, also if that is a file of its own such as `tests.rs`, and **Insert
all that pass** takes several at once. Undo takes them back.

Nobody has read these tests when they run, so they run on their own: they see
the project with the text of your editors, but nothing that they or the build
write gets into it, all other files are read-only, and they reach neither the
network nor your other programs. This needs Linux with user namespaces and
util-linux 2.39. Elsewhere the tests do not run, and the panel says why. They do
not run either if the project is built into a folder outside of itself.

Change code of one form in all places without AI. Change one place by hand, leave
the caret there and choose **Repeat Change Elsewhere…** in the context menu, in an
editor or in a review. RetroWork makes a rule from your change, for example
`open($path, true) ==>> open_new($path)`, and shows it in *Refactoring*, where you
can correct it. `Enter` finds the other places by their meaning: `$path` is any
code, and only calls of this very function are found, so keep the old function
until then. A method is found by its name, whatever type has it. You see all
changes before they are made. Code > Replace Structurally… takes a rule that you
type.

Rename Symbol (`F2`) asks for the new name. If nothing can be renamed at the caret,
the dialog says so before you type a name, and a name that is refused comes back
with the reason. Edits to several files or any closed
file show a line-by-line preview in *Refactoring*, which has the keyboard then.
**Apply** or `Enter` makes the changes, **Cancel** or `Escape` discards them, and
the arrow keys and `Page Down` scroll. Open files change in their editors and
still need saving. Closed files change on disk. Actions can create, move and
delete files inside the workspace, together with their folders. A code action
that creates one source file, such as creating a missing module, opens that file.
The preview shows both names of a file that moves, with only the lines that
change in it. Existing destinations are protected. A moved tab follows its file
to the final destination and keeps its unsaved text.
A deleted tab keeps its buffer for Undo Language Edit or Save As. If the
former path is recreated, it opens in a separate tab and Undo refuses to
replace it.

Code > Undo Language Edit restores the last complete change, including closed
and created files, and closes the tab of a created file. If the file or its tab
has changed since, Undo is refused and the tab stays. RetroWork sends the
language server the exact text of affected closed files and asks again before
showing the preview. If the retry names another existing closed file, RetroWork
refuses the whole edit and names that file. A code action that came with its edit must
have a unique title and kind in both responses to be retried. Some actions run a command
of the language server: what it changes is shown and undone in the same way, and
**Cancel** also ends the command. Actions that cannot be used at this place stand at the
end of the list with the reason. Apply and Undo check the affected buffers
and files while disk work runs in the background. Refactoring cannot start
another language edit until that operation finishes. If an affected buffer
changes during the operation, RetroWork restores its disk writes and
keeps the newer text. If an outside writer changes a file just published by the
edit, RetroWork keeps the outside change and restores the other writes.
Editing or closing an affected tab after Apply prevents this undo. Saving it does
not, unless the edit moved or deleted its file.
Regular UTF-8 files within the server's workspace are eligible for disk edits. Ignored
files, generated output, directory operations and actions that require a
separate server command are outside this workflow.

Expand a library, binary or other target in Projects to browse its Rust modules.
Double-click a module to open its file, or its declaration if it has none, and
use **Open Declaration** in its context menu to jump to the line that declares
it. The tree follows unsaved edits and the build configuration. Next to a module
stand its conditions, such as `cfg(feature = "extra")`, with **inactive** if the
build leaves it out and **file not found** if its file is missing. RetroWork
reads the modules from the sources, including `#[path]` and `mod.rs`, so the tree
is there before rust-analyzer is ready. Modules that only a macro declares are
not listed. Modules that only tests use have a flask for an icon and follow the
others.

**Go > Go to Test or Tested Code** (`Ctrl+Shift+T`) goes from a function or type
to the first test in the same file that mentions it, and back to where you were.
Tests in a file of their own (`mod tests;`) open there.

Cargo discovery runs in the background. *Workspace Packages* marks default
members and shows libraries, binaries, tests, examples, benchmarks and build
scripts by package and kind. Build and Test select an individual Cargo target
where Cargo supports it. Run selects an executable binary or example. Build
scripts run when Cargo builds their package.

Expand a package's *Dependencies* row to see normal, dev and build dependencies
with their version, source and features. Expand a dependency to follow its
transitive dependencies, or open its source from the tree. **More dependencies**
continues a long or deep list on a new page. Go to Definition,
Show Documentation and Find References work in read-only dependency tabs using
the owning workspace's rust-analyzer. Shared files elsewhere in a Git checkout
use that same analyzer, and so does the source of the standard library if the
toolchain has the `rust-src` component. If a local dependency becomes a workspace member,
reload restores editing in its open tab when the file is writable.
File Finder searches project files and excludes dependency checkouts by
default. **Tools > Include Dependency Sources**
adds them to the search until you turn the option off.
Clean dependency tabs update when the file changes on disk.

Right-click a package's **Dependencies** row to add, remove or update
dependencies. For **Add Dependency**, enter a crate name or `name@version`,
optional features, and Normal, Dev or Build. **Remove Dependency** takes the
name declared in the manifest and its kind. **Update Dependencies** takes a
Cargo package specification. Leave it blank to update the workspace lockfile
for all packages. Review the command and choose **Run** to start it.
Save or discard unsaved changes in workspace manifests or the lockfile first.
Build in Output shows Cargo's output, including errors. RetroWork refreshes the
project after Cargo exits or stops and keeps any files Cargo wrote. Use Cargo
configuration for registries and credentials. Git and path declarations,
renames, and target-specific changes can be edited in Cargo.toml.

Cargo reads a locked graph from the local cache. Project Health reports a missing
lockfile or unavailable dependency. The target tree and declared requirements
remain available, with Reload Project to retry after preparing the lockfile or
cache. Discovery uses Cargo's default feature selection across platforms.
Build, Run and Test can compile and execute build scripts and procedural macros.
Use those actions only on projects you trust.

For Ninja, opening runs `ninja -t targets all`. Build uses Ninja's defaults
or the selected target. Run and Test are enabled when `build.ninja` declares
those targets. Run > Clean Ninja Outputs uses `ninja -t clean`.

`fixtures/projects/` holds small projects with only local dependencies used by the tests; the
demo can open them too.

Save with **Ctrl+S** or **File → Save**; undo/redo uses **Ctrl+Z/Ctrl+Y** on Linux.
**Ctrl+Alt+S** or **File → Save All** saves dirty source documents across open
projects without switching tabs. Files already saving finish their current
snapshot; edits made during that save need a later save. Failures retain edits
and identify the affected path in Output. Saves are independent, so a failure
does not stop other documents from saving.
Tabs with unsaved changes show `*`. Closing one, or the application, offers to
save it: Enter saves, Escape goes back to the text, and **Don't Save** gives the
changes up. Saves in progress must finish first.
Build, Run, Test and Debug save the files of the project that you changed, and so
does Git before it changes files. To be asked first, set `ask-before-saving = true`
inside `[projects]`.
Saves preserve supported Unix ownership and permissions, plus ACLs and
extended attributes on Linux, and reject detected disk conflicts. A metadata
update the filesystem explicitly reports as unsupported is skipped. Other
metadata errors stop replacement.
**Ctrl+Shift+S** or **File → Save As…** opens the
system save dialog for an editable source. It keeps the same tab and undo
history, leaves the original untouched unless you choose it, and sends later
saves to the new path.

New files use exclusive creation, so a file that appears while Save As is
running is left intact. A write error can leave a partial new file. The editor
keeps the original tab and its unsaved edits.

Choosing an existing file asks **Replace _name_?** first. Only the **Replace**
button agrees. Cancel, Escape and Enter keep both files unchanged. Save As
uses Save's replacement operation in the target directory and preserves the
same metadata.
Symlinks, directories, read-only files and files open in another document,
including through an alias or in Log Explorer, are refused with a reason.
Open-file checks compare captured identities and paths in memory. If those
checks find no match for an existing target, the Save As worker also checks
current backing files before asking and after confirmation. This catches
aliases of rotated logs without reloading the viewer.
Save As replaces only the chosen hard-link entry and leaves sibling entries
intact. Ordinary Save still refuses to break hard links.
The editor verifies the entire readable target immediately before replacement,
including large or binary files. For a writable file that cannot be read it
compares metadata and the file identity when available. An edit that leaves
those values unchanged may go undetected. A detected change leaves both files
intact and reports a conflict.
An external write after the final check can still race the replacement.
Ordinary Save and Reload require read access to verify a saved file.
Some system save dialogs, including GTK's, also ask about replacing.

**Edit → Find** (**Ctrl+F**) and **Edit → Replace** (**Ctrl+H**) show a bar
above the active source: a search field, toggles for case, whole word, regular
expression and searching in the selection, previous and next buttons (Enter
and Shift+Enter in the field do the same), and the number of matches with the
current one, such as `2/7`. The matches are highlighted in the text and marked
along the scroll bar. The search field starts with the text that is selected
in a line, or else with what you searched last, also in another file. **Up**
and **Down** in the field bring back earlier searches, and **F3** and
**Shift+F3** go to the next and the previous match while the bar is closed
too. Replace adds a replacement field, which **Tab** leads to, with Replace,
which replaces the current match and moves on, and Replace All, which is one
undo step. In a regular expression `^` and `$` stand for the start and the end
of a line, and its replacement may use `$1`. When several lines are selected,
Replace starts with these lines only, which are tinted then; **In Selection**
in the bar turns that on and off. Escape or the close button hides the bar and
returns the keyboard to the editor. The text stays where it is while the bar
opens and closes. Replace is offered only for editable sources; a read-only
file can be searched. **Go → Go to Line** (**Ctrl+G**) takes `line` or
`line:column`, counted from 1, and refuses values outside the document with a
message in the bar. Limits: a search covers the active document only, and
Replace and Replace All refuse a result larger than 4 MiB; see
[docs/status.md](docs/status.md). In a log, **Ctrl+F** still moves to the
filter field.

The Edit menu has Undo, Redo, Cut, Copy, Paste and Select All, and in
**Edit > Lines** commands, with the shortcuts of NetBeans, that act on the cursor
line or on every selected line (a selection that ends at the start of a line leaves
that line out). Each is one edit, so one **Ctrl+Z** reverts it:

| Command | Shortcut |
| --- | --- |
| Toggle Comment | Ctrl+/ or Ctrl+Shift+C |
| Indent / Outdent | Alt+Shift+Right / Alt+Shift+Left |
| Duplicate Line (the copy goes below and is selected) | Ctrl+Shift+Down |
| Move Line Up / Move Line Down | Alt+Shift+Up / Alt+Shift+Down |
| Delete Line | Ctrl+E |
| Join Lines (a single line with the one below) | Ctrl+Shift+J |
| Sort Lines | |

Keys that other editors have, too, follow the code here:

| Key | What it does |
| --- | --- |
| Ctrl+Left / Ctrl+Right | Goes from name to name, also inside `self.lines.iter()`; with Shift it selects |
| Ctrl+Backspace / Ctrl+Delete | Deletes one name, or the signs or spaces before the next one |
| Home | Goes to the first letter of the line, then to its very start |
| Ctrl+X, Ctrl+C with nothing selected | Takes the whole line; Ctrl+V puts it above the line of the caret |
| Enter in a comment | Starts its next line when it splits the comment, when that line is there already, or after a space at the end; always after `///` and `//!` |
| A bracket or quote over a selection | Puts the selection between the two |
| Ctrl+Up / Ctrl+Down | Scrolls by a line and leaves the caret where it is |
| Middle mouse button | Inserts what was selected last with the mouse, here or in another program |

`editor.continue-comments = false` makes Enter end every comment.

**Expand Selection** (**Alt+Shift+.**) selects more each time: the word at the
cursor, the expression around it, what is between the brackets, the statement, the
block, and the function with its comment and attributes. **Shrink Selection**
(**Alt+Shift+,**) goes back. This works in every language with colours, without the
language server and in a read-only file.

**Edit > Add Caret** puts more carets into the text, and typing goes to all of
them. The status bar says how many there are, one **Ctrl+Z** takes back the edit
in all places, and Escape returns to one caret. **View > Code Folds** hides the
body of a block; the arrow beside its first line does the same with the mouse, and
a second click shows it again. Comments on lines below each other fold to the first
of them, and so does a run of `use` lines once the language server is ready. Both
also work in a read-only file:

| Command | Shortcut |
| --- | --- |
| Add a caret above / below | Alt+Shift+[ / Alt+Shift+] |
| Select the word, then also its next occurrence | Ctrl+D |
| Select all occurrences | Ctrl+Shift+L |
| Fold / unfold the block at the caret | Ctrl+- / Ctrl+= |
| Fold / unfold all blocks | Ctrl+Shift+- / Ctrl+Shift+= |

Alt with a click adds a caret with the mouse, and Alt+Shift with a drag selects a
rectangle. Ctrl with a click goes to the definition of a name. A selected word is
found again only as a whole word; any other selected text also inside of words.

Toggle Comment puts `// ` at the shallowest indentation of the lines, or takes
the marker out when every non-blank line has it; indentation is kept. The marker
is the one of the file's type, such as `# ` in TOML or `<!-- -->` around each
line of Markdown; a type without comments disables the command. Every line command needs a source that accepts
edits. Indent and Outdent use the editor component's own commands, so Outdent
removes one level only from a line that starts with a whole level (the Tab
width), and Indent adds a level to blank lines too. The shortcuts replace the
component's Alt+Shift+arrow keys (select by word, add a cursor above or below)
in a code editor; Ctrl+Shift+Left and Right still select by word. In Rust,
typing `(`, `[`, `{` or `"` before a blank, the end of the line or a closing
character inserts the closing one, and typing that closer steps over it;
a single quote is never paired, as it often starts a lifetime. **Enter** keeps the
indentation of the line, adds a level after an opening bracket and puts the
closing bracket on its own line when Enter is pressed between a pair. The
bracket next to the cursor and its partner get a background, also in JSON and shell
scripts; brackets in comments and strings do not count, and a document over
1 MiB is not scanned. See [docs/status.md](docs/status.md).

**File → Reload from Disk** reads a file again without closing its tab.
Unsaved edits require explicit discard confirmation. A successful reload adopts
the disk contents as the saved baseline, and Undo brings the last text back. The
caret and the lines on the screen stay where they are in the text. Failed reads
or edits made while reading preserve the buffer. A tab whose file cannot be read says
why and has the button **Try Again**.

Open files are watched for changes made by other programs, including deletion
and atomic replacement (write a temporary file, then rename it). A document
without unsaved edits shows the new contents, noted in Output, in the same way
as after Reload from Disk. A document with unsaved edits keeps its text and
shows *Conflict: file changed on disk* (or *deleted on disk*) until you reload
from disk or save. Saving over a conflict is refused. If a file is gone, for
example because you switched to another branch, its tab says *deleted* and
keeps the text until you close it or the file comes back. Your own saves are
not reported as changes. Files that you may not write follow the disk, too.
Watching ends when the tab closes. If the system cannot watch a file, Output
says so, and RetroWork tries it again.

## Keyboard shortcuts

Open **Tools > Keyboard Shortcuts** with the menu or **Ctrl+Alt+Shift+K**.
Filter by command name, menu, command ID, or key. Click a command, or press
`Alt+Enter` on it in the command palette, and press the new keys. The dialog
says what those keys run now, or what they do in a text field, before you
save. **Use …** brings the default back and **Remove** leaves the command
without a shortcut. The list marks the commands you changed.

The dialog writes to `keymap.toml` beside your user settings file, and keeps
the rest of that file as it is. **Open Keymap File** opens it, and creates it if
missing. Saved changes apply immediately. If the keymap is a symbolic link,
edits to its target also apply. Opening in the editor requires a UTF-8 path.

Use one TOML assignment per line with a quoted command ID. Use `workbench`
for focus outside the source editor and `editor` for focus inside it.

```toml
workbench."workbench.show-settings" = "ctrl-alt-shift-y"
editor."workbench.show-settings" = false
```

A key replaces the command's bindings in that context, and is taken from any
command that has it by default. Use `false` to remove them. The last valid
assignment for a command and context wins. The view shows invalid lines with
their file and line number, and keys you gave to two commands with the names
of both. Menus show the binding for the context in which they were opened.
Deleting the file restores the NetBeans-style defaults.

The keymap is user-wide and limited to 1 MiB. It accepts one keystroke per
binding, using Ctrl or Alt with a key, or a function key spelled `f1` through
`f12`. Widget shortcuts and context-menu opener keys are outside the command
keymap.
Commands that require arguments use their contributed default arguments when
there is a single set. Supply arguments explicitly with
`{ key = "ctrl-alt-shift-y", args = { name = "example" } }` when the command
has no single default set.

## Check

| Command | What it runs |
|---|---|
| `bash scripts/check.sh` | The full gate: all checks below except suspended performance tests. Fails if any step fails or cannot run. |
| `bash scripts/check.sh --fast` | Formatting, Clippy and rustdoc for everything, then only the tests and UI scenarios that the changes since main can break. The log says what was chosen and why. See [the quick check](docs/quality.md#the-quick-check). |
| `cargo test --workspace` | Unit, integration, headless GPUI and source-rule tests. |
| `cargo run -p retrowork-testkit --bin retrowork-e2e` | Real windows driven by XTEST: one scenario for each everyday Rust workflow. Add `-- --only installed-application` for the installed release application, which needs `cargo-about`. |
| `cargo run --release -p retrowork-testkit --bin retrowork-perf` | Manual exclusive-host run; suspended from the default gate. Budgets remain in `perf/budgets.toml`. |
| `bash scripts/coverage.sh` | At least 90% aggregate line coverage across the seventeen measured packages, with a separate 90% floor across platform, Projects, Cargo, Logs and Log Stats. See [line coverage](docs/quality.md#line-coverage) for both package lists. |

Before running E2E directly, build its application and sample executable with
`cargo build -p retrowork-demo -p retrowork-plugin-sample`. For an exclusive-host
performance run, build those same packages with `--release` first.

Evidence is written to `target/check.log` (the whole gate run, including native stage duration), `target/e2e/`
(screenshots, element snapshots, event traces, `report.json`),
`target/perf/report.json` and `target/coverage/`. When `KTASK_ARTIFACT_DIR`
is set, the gate also copies the native report, evidence for the scenarios
under review and the coverage summary there as flat files.
These files are shared by the whole checkout, so only one `scripts/check.sh`
runs in it at a time; a second one fails after 10 seconds and changes nothing.
[docs/testing.md](docs/testing.md) explains the test tiers and how to add a
UI test; [docs/quality.md](docs/quality.md) explains the gates and budgets.

## Repository layout

| Path | Contents |
|---|---|
| `crates/platform` | Toolkit-independent kernel: modules, dependency validation, commands, contributions, view models, shell state, persistence, settings, packages, process plugins. |
| `crates/workbench` | GPUI presentation: the workbench window, the Settings document, the semantic element registry and the opt-in automation channel. |
| `plugins/editor` | Bundled module: editable source documents, Save, Save As, Save All, Reload from Disk, Find, Replace, Go to Line, the line commands, Back and Forward and `open_source`. |
| `plugins/projects` | Bundled module: build-tool independent projects, Build/Run/Test/Stop, their output, Problems and the provider contract. |
| `plugins/git` | Bundled module: Git status, the review of changes, staging, commits, conflicts, history, blame, branches and remotes. It uses Projects through its service. |
| `plugins/comments` | Bundled module: comments on lines of code, kept outside the code, how they find their lines again, and reviews by the assistant. |
| `plugins/comments-view` | The Comments view, drawn with GPUI. |
| `plugins/assistant` | Bundled module: answers questions about code with a language model that the user chose. |
| `plugins/suggestions` | Bundled module: the Suggestions pane with what the code at the caret lacks, and the comments that the assistant makes by itself. |
| `plugins/terminal` | Bundled module: shells in the window, their screens and the links in their text. |
| `plugins/terminal-view` | The Terminal view, drawn with GPUI. |
| `plugins/test-writer` | Bundled module: tests for the function at the caret that a language model writes, and that ran before they are shown. |
| `plugins/line-tests` | Bundled module: the tests that run the line at the caret. |
| `plugins/local-history` | Bundled module: the texts that files had before each save, and the way back to them. |
| `plugins/language-server` | Bundled module: language server processes, document synchronization, diagnostics, the code commands of the Go menu and the References view. |
| `plugins/rust` | Bundled module: the rust-analyzer adapter for Cargo workspaces and standalone packages. |
| `plugins/cargo` | Bundled module: the Cargo provider (`cargo metadata`, JSON compiler messages). |
| `plugins/ninja` | Bundled module: Ninja discovery, shared actions and a custom Clean action. |
| `plugins/remote` | Bundled module: windows for projects on other computers and in containers, and the connection to them. |
| `plugins/logs` | Bundled module: log sources, records table, filter, record detail. |
| `plugins/log-stats` | Bundled module built only on public APIs: statistics view and summary command. |
| `plugins/external-sample` | Out-of-process plugin executable; shares no code with RetroWork. |
| `packages/` | A declarative package (sample logs, filters, shortcuts) and a process package. |
| `fixtures/projects/` | Test projects: workspaces, local dependencies, build scripts, multiple targets and compile failures. |
| `apps/demo` | The demo application. |
| `crates/testkit` | UI scenarios, headless and native drivers, the E2E and performance runners. |
| `perf/budgets.toml` | Performance budgets and the measurements behind them. |
| `scripts/` | The gate scripts behind the Makefile. |

## Platform support

| Platform | Status |
|---|---|
| Linux x86_64, Xvfb with software rendering for tests | Checked: build, all gates. |
| Linux x86_64, Wayland session, nested Xwayland for tests | Checked before the gate moved to Xvfb. |
| Linux, native Wayland window | The demo runs as a Wayland client; UI tests do not cover this path. |
| macOS, Windows | Not checked. The platform crate is portable; the test harness is Linux/X11 only. |

## Status and next steps

The foundation is complete when `bash scripts/check.sh` passes; see
[docs/status.md](docs/status.md) for what is proven, what is not, and the
next steps.
